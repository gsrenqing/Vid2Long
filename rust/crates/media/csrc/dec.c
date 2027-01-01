/* v2l-media · 静态 FFmpeg 解码 shim
 *
 * 为什么用 C shim 而不是 bindgen：见 GATE0_REPORT（不用 libclang，也不该把解码器
 * 边界交给自动生成）。Rust 侧只见不透明指针 + POD，结构体布局全在本文件里。
 *
 * 契约（docs/RUST_REWRITE_PLAN_v2.md §4.6）：
 *  - 帧率/时间基保持有理数，不做浮点往返
 *  - 帧索引语义 = 「解码输出的显示序号」（avcodec_receive_frame 返回显示序）
 *  - 旋转不在这里做，由 Rust 侧在 decode → oriented ROI 边界做一次
 *  - limited/full range 只报告，不做转换（转换统一走 swscale 默认参数）
 *  - 坏尾帧返回明确错误码，不当作正常结束
 */

#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libswscale/swscale.h>
#include <libavutil/imgutils.h>
#include <libavutil/opt.h>
#include <libavutil/display.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define V2_OK          0
#define V2_SEEK_SKEW   1   /* 成功，但实际帧号与请求不同（关键帧间隔所致） */
#define V2_E_BADARG   -1
#define V2_E_NOTOPEN  -2
#define V2_E_CANCEL   -3
#define V2_E_EOF      -4
#define V2_E_DECODE   -5
#define V2_E_LOOP     -6
#define V2_E_SWS      -7
#define V2_E_NOMEM    -8

typedef struct V2Dec {
    AVFormatContext* fmt;
    AVCodecContext* dec;
    AVStream* st;
    struct SwsContext* sws;
    int stream_index;
    int sws_fmt;          /* 当前 sws 输出格式，-1 = 未建 */
    int w, h;
    AVPacket* pkt;
    AVFrame* frame;
    unsigned char* buf;
    int buf_cap;
    int64_t next_index;   /* 下一帧预计的显示序号，-1 = 未知 */
    int eof_sent;         /* 已送 NULL 包进入 drain */
    int eof;              /* 已确认没有更多帧 */
    const unsigned char* cancel;  /* 指向 Rust AtomicBool 的那一个字节 */
} V2Dec;

typedef struct V2Info {
    int width, height;
    int fps_num, fps_den;
    long long nb_frames;
    int codec_id;
    int pix_fmt;
    long long duration_ms;
    int rotation_deg;     /* 0 / 90 / 180 / 270 */
    int full_range;       /* 1 = JPEG/全范围 */
    char codec_name[64];
} V2Info;

unsigned int v2_avcodec_version(void) { return avcodec_version(); }

static int v2_interrupt(void* opaque) {
    V2Dec* d = (V2Dec*)opaque;
    if (d && d->cancel && *d->cancel) return 1;
    return 0;
}

static AVRational v2_frame_rate(V2Dec* d) {
    AVRational fr = d->st->avg_frame_rate;
    if (fr.num <= 0 || fr.den <= 0) fr = d->st->r_frame_rate;
    if (fr.num <= 0 || fr.den <= 0) fr = av_guess_frame_rate(d->fmt, d->st, NULL);
    if (fr.num <= 0 || fr.den <= 0) {
        AVRational bad = { 0, 1 };
        return bad;
    }
    return fr;
}

/* pts -> 显示序号。返回 -1 表示无法换算。 */
static int64_t v2_pts_to_index(V2Dec* d, int64_t pts) {
    if (pts == AV_NOPTS_VALUE) return -1;
    AVRational fr = v2_frame_rate(d);
    if (fr.num <= 0 || fr.den <= 0) return -1;
    AVRational fdur = { fr.den, fr.num };   /* 一帧多少秒 */
    return av_rescale_q(pts, d->st->time_base, fdur);
}

static int v2_rotation_deg(V2Dec* d) {
    /* 老式容器把旋转写在 metadata 的 rotate 里 */
    AVDictionaryEntry* e = av_dict_get(d->st->metadata, "rotate", NULL, AV_DICT_IGNORE_SUFFIX);
    if (e && e->value) {
        int r = atoi(e->value) % 360;
        if (r < 0) r += 360;
        return r;
    }
    /* 新版容器（绝大多数手机 mp4，以及 ffmpeg 5+ 自己写出的文件）把旋转放在
       显示矩阵 side data 里，metadata 里什么都没有 —— 只读 rotate 会一律得到 0，
       手机竖拍素材就会按「横躺」的方向去拼接。
       av_display_rotation_get 返回的是逆时针角度，这里统一换算成顺时针。 */
    const AVPacketSideData* sd = d->st->codecpar->coded_side_data;
    int nb = d->st->codecpar->nb_coded_side_data;
    for (int i = 0; i < nb; i++) {
        if (sd[i].type == AV_PKT_DATA_DISPLAYMATRIX && sd[i].size >= 9 * 4) {
            double deg = av_display_rotation_get((const int32_t*)sd[i].data);
            if (!isnan(deg)) {
                int r = (int)llround(-deg) % 360;
                if (r < 0) r += 360;
                return r;
            }
        }
    }
    return 0;
}

void v2_close(V2Dec* d);

V2Dec* v2_open(const char* path, const unsigned char* cancel, V2Info* info,
               char* err, int errlen) {
    if (err && errlen > 0) err[0] = 0;
    av_log_set_level(AV_LOG_ERROR);

    V2Dec* d = (V2Dec*)calloc(1, sizeof(V2Dec));
    if (!d) return NULL;
    d->cancel = cancel;
    d->next_index = 0;
    d->sws_fmt = -1;

    d->fmt = avformat_alloc_context();
    if (!d->fmt) { free(d); return NULL; }
    d->fmt->interrupt_callback.callback = v2_interrupt;
    d->fmt->interrupt_callback.opaque = d;

    int ret = avformat_open_input(&d->fmt, path, NULL, NULL);
    if (ret < 0) {
        if (err) snprintf(err, errlen, "avformat_open_input = %d（路径不存在/格式不支持/被拦截）", ret);
        free(d);
        return NULL;
    }
    ret = avformat_find_stream_info(d->fmt, NULL);
    if (ret < 0) {
        if (err) snprintf(err, errlen, "find_stream_info = %d", ret);
        v2_close(d);
        return NULL;
    }
    d->stream_index = av_find_best_stream(d->fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (d->stream_index < 0) {
        if (err) snprintf(err, errlen, "没有视频流");
        v2_close(d);
        return NULL;
    }
    d->st = d->fmt->streams[d->stream_index];
    const AVCodec* codec = avcodec_find_decoder(d->st->codecpar->codec_id);
    if (!codec) {
        if (err) snprintf(err, errlen, "codec_id %d 无解码器（可能被裁剪清单去掉）",
                          (int)d->st->codecpar->codec_id);
        v2_close(d);
        return NULL;
    }
    d->dec = avcodec_alloc_context3(codec);
    if (!d->dec) { v2_close(d); return NULL; }
    avcodec_parameters_to_context(d->dec, d->st->codecpar);
    d->dec->thread_count = 0;   /* 自动多线程 */
    ret = avcodec_open2(d->dec, codec, NULL);
    if (ret < 0) {
        if (err) snprintf(err, errlen, "avcodec_open2 = %d", ret);
        v2_close(d);
        return NULL;
    }

    d->w = d->dec->width;
    d->h = d->dec->height;

    d->pkt = av_packet_alloc();
    d->frame = av_frame_alloc();
    if (!d->pkt || !d->frame) { v2_close(d); return NULL; }

    if (info) {
        AVRational fr = v2_frame_rate(d);
        info->width = d->w;
        info->height = d->h;
        info->fps_num = fr.num;
        info->fps_den = fr.den;
        info->nb_frames = (long long)d->st->nb_frames;   /* 0 = 不可靠，见 Gate 0 N-5 */
        info->codec_id = (int)d->st->codecpar->codec_id;
        info->pix_fmt = (int)d->dec->pix_fmt;
        info->duration_ms = d->st->duration > 0
            ? (long long)(d->st->duration * d->st->time_base.num * 1000 / d->st->time_base.den)
            : (d->fmt->duration > 0 ? (long long)(d->fmt->duration * 1000 / AV_TIME_BASE) : 0);
        info->rotation_deg = v2_rotation_deg(d);
        info->full_range = (d->dec->color_range == AVCOL_RANGE_JPEG) ? 1 : 0;
        snprintf(info->codec_name, sizeof(info->codec_name), "%s", codec->name ? codec->name : "?");
    }
    return d;
}

static int v2_want_fmt(int out_fmt) {
    return out_fmt == 0 ? (int)AV_PIX_FMT_GRAY8 : (int)AV_PIX_FMT_BGR24;
}

static int v2_convert(V2Dec* d, int out_fmt, const unsigned char** out,
                      int* stride, int* ow, int* oh) {
    int target = v2_want_fmt(out_fmt);
    int bpp = (out_fmt == 0) ? 1 : 3;

    if (!d->sws || d->sws_fmt != target) {
        if (d->sws) { sws_freeContext(d->sws); d->sws = NULL; }
        d->sws = sws_getContext(d->w, d->h, d->dec->pix_fmt,
                                d->w, d->h, (enum AVPixelFormat)target,
                                SWS_BILINEAR, NULL, NULL, NULL);
        d->sws_fmt = target;
        if (!d->sws) return V2_E_SWS;
    }

    int need = d->w * d->h * bpp;
    if (d->buf_cap < need) {
        free(d->buf);
        d->buf = (unsigned char*)malloc((size_t)need);
        d->buf_cap = d->buf ? need : 0;
        if (!d->buf) return V2_E_NOMEM;
    }
    unsigned char* dst[4] = { d->buf, NULL, NULL, NULL };
    int dls[4] = { d->w * bpp, 0, 0, 0 };
    sws_scale(d->sws, (const unsigned char* const*)d->frame->data,
              d->frame->linesize, 0, d->h, dst, dls);

    *out = d->buf;
    *stride = d->w * bpp;
    *ow = d->w;
    *oh = d->h;
    return V2_OK;
}

static int v2_do_seek(V2Dec* d, int64_t index) {
    AVRational fr = v2_frame_rate(d);
    int64_t ts;
    if (fr.num > 0 && fr.den > 0) {
        AVRational fdur = { fr.den, fr.num };
        ts = av_rescale_q(index, fdur, d->st->time_base);
    } else {
        ts = index;  /* 没法换算就按 tick 当帧 */
    }
    int ret = av_seek_frame(d->fmt, d->stream_index, ts, AVSEEK_FLAG_BACKWARD);
    if (ret < 0) return V2_E_DECODE;
    avcodec_flush_buffers(d->dec);
    d->next_index = -1;
    d->eof_sent = 0;
    d->eof = 0;
    return V2_OK;
}

/* 读第 index 帧（显示序号）。out 指向内部缓冲，下次调用前有效。 */
int v2_read_frame(V2Dec* d, long long index, int out_fmt,
                  const unsigned char** out, int* stride, int* ow, int* oh,
                  long long* actual) {
    if (!d) return V2_E_NOTOPEN;
    if (index < 0) return V2_E_BADARG;
    if (d->cancel && *d->cancel) return V2_E_CANCEL;

    /* 定位条件：当前位置未知、往回走、或跳得太远（顺序扫更划算的区间才顺序读） */
    if (d->next_index < 0 || index < d->next_index || index > d->next_index + 12) {
        int rc = v2_do_seek(d, index);
        if (rc != V2_OK) return rc;
    }

    long long guard = 0;
    for (;;) {
        if (d->cancel && *d->cancel) return V2_E_CANCEL;
        if (d->eof) return V2_E_EOF;
        if (++guard > 4000000LL) return V2_E_LOOP;

        int ret = avcodec_receive_frame(d->dec, d->frame);
        if (ret == 0) {
            int64_t idx = v2_pts_to_index(d, d->frame->best_effort_timestamp);
            if (idx < 0) idx = (d->next_index >= 0) ? d->next_index : index;

            if (idx < index) {                 /* 还没到目标，继续往后 */
                d->next_index = idx + 1;
                av_frame_unref(d->frame);
                continue;
            }
            int rc = v2_convert(d, out_fmt, out, stride, ow, oh);
            if (rc != V2_OK) { av_frame_unref(d->frame); return rc; }
            if (actual) *actual = (long long)idx;
            d->next_index = idx + 1;
            av_frame_unref(d->frame);
            return (idx == index) ? V2_OK : V2_SEEK_SKEW;
        }
        if (ret == AVERROR_EOF) { d->eof = 1; return V2_E_EOF; }
        if (ret != AVERROR(EAGAIN)) return V2_E_DECODE;

        /* 需要喂包 */
        if (d->eof_sent) { d->eof = 1; return V2_E_EOF; }
        int r = av_read_frame(d->fmt, d->pkt);
        if (r < 0) {
            avcodec_send_packet(d->dec, NULL);   /* 进入 drain，把缓冲里的帧吐出来 */
            d->eof_sent = 1;
            continue;
        }
        if (d->pkt->stream_index != d->stream_index) {
            av_packet_unref(d->pkt);
            continue;
        }
        r = avcodec_send_packet(d->dec, d->pkt);
        av_packet_unref(d->pkt);
        /* 坏包（r < 0 且非 EAGAIN）跳过，不让单包错误中断整个序列 */
    }
}

void v2_close(V2Dec* d) {
    if (!d) return;
    if (d->buf) free(d->buf);
    if (d->frame) av_frame_free(&d->frame);
    if (d->pkt) av_packet_free(&d->pkt);
    if (d->sws) sws_freeContext(d->sws);
    if (d->dec) avcodec_free_context(&d->dec);
    if (d->fmt) avformat_close_input(&d->fmt);
    free(d);
}
