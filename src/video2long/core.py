# -*- coding: utf-8 -*-
"""
视频转长图 v0.1 · 拼接内核

约束（见 v0.1 需求基线）：
  · 仅处理 60 秒以内的片段（超长由界面裁剪，内核只校验）
  · 仅处理垂直/横向的单向滚动或摇拍
  · 以文字、表单类画面为主要目标，实拍影像尽力而为

算法流程：
  1. 统计采样帧的逐像素时间维标准差 → 识别上下固定条、识别画面固定元素（悬浮按钮/Banner）
  2. 分条带行剖面匹配求帧间位移 → 同时得到倾角（左/右条带位移差）
  3. 覆盖率画布粘贴：固定元素像素永不写入，由相邻帧的同一内容补上
  4. 空洞回填 + 质量报告
"""

import math
import os
import shutil
import tempfile
import time

import cv2
import numpy as np


# ---------------------------------------------------------------- 基础工具


class Cancelled(Exception):
    pass


# 调试开关：V2L_DEBUG_TAIL=1 时打印贴齐末尾的定位/写入情况
_DBG_TAIL = bool(os.environ.get('V2L_DEBUG_TAIL'))
# 排查用：V2L_NO_PAD=1 关掉画布向上扩展
_NO_PAD = bool(os.environ.get('V2L_NO_PAD'))


def open_capture(path):
    """打开视频；中文/特殊字符路径失败时用 ASCII 硬链接兜底"""
    cap = cv2.VideoCapture(path)
    if cap.isOpened():
        return cap, None
    tmpdir = tempfile.mkdtemp(prefix='v2l_')
    ext = os.path.splitext(path)[1] or '.mp4'
    link = os.path.join(tmpdir, 'src' + ext)
    try:
        os.link(path, link)
    except OSError:
        shutil.copy2(path, link)
    cap = cv2.VideoCapture(link)
    if not cap.isOpened():
        shutil.rmtree(tmpdir, ignore_errors=True)
        raise IOError('无法打开视频：%s' % path)
    return cap, tmpdir


def probe(path):
    cap, tmp = open_capture(path)
    try:
        fps = cap.get(cv2.CAP_PROP_FPS) or 30.0
        frames = int(cap.get(cv2.CAP_PROP_FRAME_COUNT) or 0)
        w = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH) or 0)
        h = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT) or 0)
        return {
            'path': path,
            'fps': round(float(fps), 2),
            'frames': frames,
            'width': w,
            'height': h,
            'duration': (frames / fps) if fps else 0.0,
            'size_mb': os.path.getsize(path) / 1048576.0,
        }
    finally:
        cap.release()
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)


def _prep(frame, rect, rotate):
    x0, y0, x1, y1 = rect
    f = frame[y0:y1, x0:x1]
    if rotate:
        f = cv2.rotate(f, cv2.ROTATE_90_CLOCKWISE)
    return f


def _iter_frames(cap, indices, rect, rotate, cancel=lambda: False):
    """按帧号顺序取图，中间用 grab 跳帧

    索引先做"严格递增去重"：重复的 target 会被读成后面不同的帧
    （极短选区时统计采样、自动轴采样都出现过重复索引），
    去重后 yield 的 target 与调用方拿到的帧一一对应。
    """
    seq = []
    for t in indices:
        t = int(t)
        if not seq or t > seq[-1]:
            seq.append(t)
    if not seq:
        return
    cap.set(cv2.CAP_PROP_POS_FRAMES, seq[0])
    cur = seq[0]
    for target in seq:
        while cur < target:
            if not cap.grab():
                return
            cur += 1
        ok, frame = cap.read()
        cur += 1
        if not ok:
            return
        if cancel():
            raise Cancelled()
        yield target, _prep(frame, rect, rotate)


# ---------------------------------------------------------------- 位移估计


def _row_profile(gray):
    return cv2.GaussianBlur(gray, (1, 5), 0).mean(axis=1).astype(np.float32)


def _match_profile(prev, cur, max_shift, min_shift=0):
    """cur[y] ≈ prev[y + s]，返回 (最小平均绝对差, s)"""
    h = len(prev)
    best_d, best_s = 1e9, 0
    hi = int(min(max_shift, h - 12))
    for s in range(int(min_shift), hi + 1):
        a = prev[s:]
        b = cur[:h - s]
        d = float(np.abs(a - b).mean())
        if d < best_d:
            best_d, best_s = d, s
    return best_d, best_s


def _subpixel(prev, cur, s):
    """抛物线插值，取到 0.1 像素；s 可为负（画面反向滚动）"""
    h = len(prev)

    def err(x):
        xi = int(round(x))
        if xi >= h - 8 or xi <= -(h - 8):
            return 1e9
        if xi >= 0:
            a, b = prev[xi:], cur[:h - xi]
        else:
            a, b = prev[:h + xi], cur[-xi:]
        if len(a) < 8:
            return 1e9
        return float(np.abs(a - b).mean())

    e0, e1, e2 = err(s - 1), err(s), err(s + 1)
    denom = (e0 - 2 * e1 + e2)
    if abs(denom) < 1e-6:
        return float(s)
    delta = 0.5 * (e0 - e2) / denom
    return float(s) + max(-0.6, min(0.6, delta))


def _profile_err(p_prev, p_cur, s, weight=None):
    """一维行剖面在位移 s 下的失配，s 可为负（反向滚动）"""
    n = len(p_prev)
    si = int(s)
    if si >= n - 8 or si <= -(n - 8):
        return 1e9
    if si >= 0:
        a, b = p_prev[si:], p_cur[:n - si]
        ww = None if weight is None else np.minimum(weight[si:], weight[:n - si])
    else:
        a, b = p_prev[:n + si], p_cur[-si:]
        ww = None if weight is None else np.minimum(weight[:n + si], weight[-si:])
    if len(a) < 8:
        return 1e9
    if weight is None or ww is None:
        return float(np.abs(a - b).mean())
    tot = float(ww.sum())
    if tot < 0.08 * len(ww):
        return float(np.abs(a - b).mean())
    return float((np.abs(a - b) * ww).sum() / tot)


def _strip_offset(prev, cur, x0, x1, s, win):
    """条带内的位移，返回 (位移, 显著性)；显著性低说明该条带没有可用纹理"""
    h = prev.shape[0]
    pl = _row_profile(prev[:, x0:x1])
    cl = _row_profile(cur[:, x0:x1])
    lo = max(0, int(s - win))
    hi = int(min(h - 12, s + win))
    errs = []
    for k in range(lo, hi + 1):
        errs.append((float(np.abs(pl[k:] - cl[:h - k]).mean()), k))
    if not errs:
        return None, 0.0
    errs.sort()
    e1, s1 = errs[0]
    e2 = next((e for e, k in errs if abs(k - s1) > 2), e1 + 1e-6)
    return s1, (e2 - e1) / max(e2, 1e-3)


def _rotate(gray, deg):
    if abs(deg) < 1e-3:
        return gray
    h, w = gray.shape
    m = cv2.getRotationMatrix2D((w / 2.0, h / 2.0), deg, 1.0)
    return cv2.warpAffine(gray, m, (w, h), flags=cv2.INTER_LINEAR,
                          borderMode=cv2.BORDER_REPLICATE)


def _tilt_deg(prev_small, cur_small, limit=3.0, step_deg=0.5):
    """把当前帧按候选角度旋转后做匹配，取残差最小的角度（度）

    只有明显优于 0° 的角度才算数，避免周期性行纹路把角度拉偏。
    """
    best = (1e9, 0.0)
    err0 = None
    pp = _row_profile(prev_small)
    deg = -limit
    while deg <= limit + 1e-6:
        img = _rotate(cur_small, deg)
        pc = _row_profile(img)
        e, _ = _match_profile(pp, pc, 120)
        if abs(deg) < 1e-6:
            err0 = e
        if e < best[0]:
            best = (e, deg)
        deg += step_deg
    if err0 is None or best[1] == 0.0:
        return 0.0
    if best[0] > err0 * 0.75:      # 提升不到 25%，视为无倾角
        return 0.0
    return best[1]


def _refine_profile(p_prev, p_cur, s0, rad=6, max_shift=None):
    """在 s0 附近用行剖面做整数+亚像素精修（s 可为负）"""
    lo = int(math.floor(s0)) - rad
    hi = int(math.ceil(s0)) + rad
    if max_shift:
        lo = max(lo, -int(max_shift))
        hi = min(hi, int(max_shift))
    best = (1e9, int(round(s0)))
    for s in range(lo, hi + 1):
        e = _profile_err(p_prev, p_cur, s)
        if e < best[0]:
            best = (e, s)
    err, s_int = best
    return _subpixel(p_prev, p_cur, s_int), err


def _edge_rows(gray):
    """每行的横向边缘能量，用来给匹配加权：空白行不参与表决"""
    gx = cv2.Sobel(gray, cv2.CV_32F, 1, 0, ksize=3)
    return np.abs(gx).mean(axis=1).astype(np.float32) + 1.0


def _wide_search(prev, cur, max_shift):
    """按边缘能量加权的全局搜索，专治白底页面的大幅拖动（相位相关会失效）"""
    h = len(prev)
    p_prev = _row_profile(prev)
    p_cur = _row_profile(cur)
    w_prev = _edge_rows(prev)
    w_cur = _edge_rows(cur)
    hi = int(min(max_shift, h - 24))
    best = (1e9, 0)
    for s in range(4, hi + 1):
        a = p_prev[s:]
        b = p_cur[:h - s]
        w = np.minimum(w_prev[s:], w_cur[:h - s])
        tot = float(w.sum())
        if tot <= 0:
            continue
        e = float((np.abs(a - b) * w).sum() / tot)
        if e < best[0]:
            best = (e, s)
    return best


def _ncc_band_shift(a, b, band, max_shift_scaled, y0):
    """在 b 中找 a 的 y0 起始条带，返回 (位移(降采样后), 峰值)"""
    hb = a.shape[0]
    y0 = int(max(0, min(y0, hb - band)))
    templ = a[y0:y0 + band]
    res = cv2.matchTemplate(b, templ, cv2.TM_CCOEFF_NORMED)
    curve = res[:, 0]
    # 只在该条带原位置 ±max_shift 内找，否则整幅模板匹配会跑到画面另一端
    lo = int(max(0, y0 - max_shift_scaled))
    hi = int(min(len(curve) - 1, y0 + max_shift_scaled))
    if hi < lo:
        return y0, 0.0
    k = int(lo + np.argmax(curve[lo:hi + 1]))
    return y0 - k, float(curve[k])


def _ncc_offset(prev_gray, cur_gray, max_shift, weight=None, down=4):
    """多条带归一化互相关投票：对运动模糊、明暗变化、白底页面都更稳

    返回 (位移, 置信度)。取三条带分别匹配，位移聚成一簇才认账。
    weight（每行"在动"的权重）用来把候选条带压到真正滚动的内容上，
    否则大片固定栏/悬浮卡片的静止纹理会把结果拉回 0。
    """
    h, w = prev_gray.shape
    tw = max(64, w // down)
    th = max(48, h // down)
    a = cv2.resize(prev_gray, (tw, th), interpolation=cv2.INTER_AREA)
    b = cv2.resize(cur_gray, (tw, th), interpolation=cv2.INTER_AREA)
    band = max(12, th // 8)
    max_s = max(4, int(max_shift // down))

    # 依纹理密度排候选起带行，避开空白区
    edge = np.abs(cv2.Sobel(a, cv2.CV_32F, 1, 0, ksize=3)).mean(axis=1)
    if weight is not None and len(weight) >= 4:
        wa = cv2.resize(np.asarray(weight, np.float32).reshape(-1, 1), (1, th),
                        interpolation=cv2.INTER_AREA).ravel()
        edge = edge * (0.10 + 0.90 * np.clip(wa, 0.0, 1.0))
    score = np.convolve(edge, np.ones(band), 'valid')
    cands = []
    for y0 in np.argsort(score)[::-1]:
        if all(abs(int(y0) - c) > band for c in cands):
            cands.append(int(y0))
        if len(cands) >= 3:
            break

    votes = []
    for y0 in cands:
        d, peak = _ncc_band_shift(a, b, band, max_s, y0)
        votes.append((d, peak))
    if not votes:
        return None, 0.0

    # 取峰值最高的一条带作基准，再找与它相近的票
    votes.sort(key=lambda v: -v[1])
    base_d, base_peak = votes[0]
    agree = [v for v in votes if abs(v[0] - base_d) <= 2]
    if base_peak < 0.35:
        return base_d * down, base_peak * 0.5
    if len(agree) == 1 and len(votes) >= 3:
        # 只有一条带支持，看是否有第二个相距较远的候选：有就判低置信
        if votes[1][1] > base_peak * 0.9 and abs(votes[1][0] - base_d) > 2:
            return base_d * down, base_peak * 0.45
    d = float(np.median([v[0] for v in agree]))
    conf = float(np.mean([v[1] for v in agree]))
    if len(agree) >= 2:
        conf = min(1.0, conf + 0.15)
    return d * down, conf


def _pixel_error(a, b, s, w):
    """二维（不再按行压扁）的重叠失配。行剖面会把左右结构压掉，
    桌面图标、宫格这类"按行重复"的画面就会锁到错误的行距上。
    s 可为负：负值表示这一帧相对上一帧往上回滚。"""
    h = a.shape[0]
    s = int(s)
    if s >= h - 3 or s <= -(h - 3):
        return 1e9
    if s >= 0:
        d = np.abs(a[s:] - b[:h - s])
        ww = None if w is None else np.minimum(w[s:], w[:h - s])
    else:
        d = np.abs(a[:h + s] - b[-s:])
        ww = None if w is None else np.minimum(w[:h + s], w[-s:])
    if d.size == 0:
        return 1e9
    if ww is None:
        return float(d.mean())
    tot = float(ww.sum())
    if tot <= 0:
        return float(d.mean())
    return float((d * ww[:, None]).sum() / (tot * d.shape[1]))


def _pixel_search(a, b, w, max_s):
    """含 s=0 的有符号全范围搜：没有位移时必须能取到 0，反向时必须能取到负值，
    否则几百对累积下来整张图会被拉长或反向段被整段吞掉。"""
    best = (1e9, 0)
    for s in range(-max_s, max_s + 1):
        e = _pixel_error(a, b, s, w)
        if e < best[0]:
            best = (e, s)
    return best


def _weighted_error(p_prev, p_cur, s, weight=None):
    """按行权重算 s 位移下的剖面失配。低权重（静止）行不参与表决。"""
    return _profile_err(p_prev, p_cur, s, weight)


def _search_weighted(p_prev, p_cur, max_shift, weight=None):
    """加权有符号全范围粗搜 + 邻域细化（必须包含 0 与负位移）"""
    hi = int(min(max_shift, len(p_prev) - 12))
    steps = [s for s in range(-hi, hi + 1, 2)]
    if 0 not in steps:
        steps.append(0)
    best = (1e9, 0)
    for s in steps:
        e = _weighted_error(p_prev, p_cur, s, weight)
        if e < best[0]:
            best = (e, s)
    c = best[1]
    for s in range(max(-hi, c - 3), min(hi, c + 3) + 1):
        e = _weighted_error(p_prev, p_cur, s, weight)
        if e < best[0]:
            best = (e, s)
    return best


def _phase_shift(prev_gray, cur_gray, max_shift):
    """相位相关兜底：图标、照片这类低频大块内容，行剖面经常给不出唯一解。"""
    h, w = prev_gray.shape
    if h < 16 or w < 16:
        return None, 0.0
    win = cv2.createHanningWindow((w, h), cv2.CV_32F)
    a = cv2.Laplacian(prev_gray, cv2.CV_32F) * win
    b = cv2.Laplacian(cur_gray, cv2.CV_32F) * win
    try:
        (dx, dy), resp = cv2.phaseCorrelate(np.float32(a), np.float32(b))
    except cv2.error:
        return None, 0.0
    if abs(dx) > max(w * 0.03, 10):
        return None, float(resp)
    s = -float(dy)
    if abs(s) > max_shift:
        return None, float(resp)
    return s, float(resp)


def _block_offset(prev_gray, cur_gray, max_shift, down=2, min_agree=4):
    """多块模板匹配投票，专治规则宫格（桌面图标、商品格子）的周期性错锁。

    整幅/行剖面对"每个格子长得一模一样"的内容没有分辨力，位移锁到相邻格
    （差一个格距）两边的残差几乎相同；但每个格子里图标的花纹不同，
    取若干个小块各自匹配，只有锁对了位置这些块才会给出一致答案。

    返回 (位移, 一致块数, 平均峰值)；不可靠时返回 (None, 0, 0.0)。
    """
    h, w = prev_gray.shape
    if h < 80 or w < 120:
        return None, 0, 0.0
    sw, sh = max(48, w // down), max(48, h // down)
    a = cv2.resize(prev_gray, (sw, sh), interpolation=cv2.INTER_AREA)
    b = cv2.resize(cur_gray, (sw, sh), interpolation=cv2.INTER_AREA)
    bh = int(max(12, min(sh // 3, 96 // down)))
    bw = int(max(12, min(sw // 4, 96 // down)))
    xs = (0.14, 0.42, 0.70)
    ys = (0.18, 0.46, 0.74)

    ds, peaks = [], []
    for fy in ys:
        for fx in xs:
            y0 = int(min(max(0, sh * fy), sh - bh))
            x0 = int(min(max(0, sw * fx), sw - bw))
            templ = a[y0:y0 + bh, x0:x0 + bw]
            if float(templ.std()) < 6.0:      # 纯色块没有信息
                continue
            res = cv2.matchTemplate(b, templ, cv2.TM_CCOEFF_NORMED)
            k = int(np.argmax(res))
            iy, ix = np.unravel_index(k, res.shape)
            peak = float(res[iy, ix])
            dy = (y0 - int(iy)) * down
            if peak < 0.45 or abs(dy) > max_shift:
                continue
            ds.append(float(dy))
            peaks.append(peak)

    if len(ds) < min_agree:
        return None, len(ds), 0.0
    arr = np.asarray(ds, np.float32)
    pk = np.asarray(peaks, np.float32)
    med = float(np.median(arr))
    tol = max(2.0, 2.0 * down)
    agree = np.abs(arr - med) <= tol
    n = int(agree.sum())
    if n < min_agree:
        return None, n, 0.0
    return float(np.median(arr[agree])), n, float(pk[agree].mean())


def _match_offset(prev_gray, cur_gray, max_shift, weight=None):
    """位移估计：三条带 NCC / 加权行剖面 / 相位相关 / 二维粗搜 四个候选，
    再统一用二维重叠失配择优（二维能区分"行距整数倍"的错误锁定）。

    返回 (位移, 置信度, 残差)。
    """
    p_prev = _row_profile(prev_gray)
    p_cur = _row_profile(cur_gray)
    d_ncc, conf_ncc = _ncc_offset(prev_gray, cur_gray, max_shift, weight)
    e_prof, s_prof = _search_weighted(p_prev, p_cur, max_shift, weight)
    d_ph, resp_ph = _phase_shift(prev_gray, cur_gray, max_shift)

    # 降采样二维图，用于候选核验
    h, w0 = prev_gray.shape
    sc = max(2, int(round(w0 / 180.0)))
    th, tw = max(24, h // sc), max(24, w0 // sc)
    sm_a = cv2.resize(prev_gray, (tw, th), interpolation=cv2.INTER_AREA).astype(np.float32)
    sm_b = cv2.resize(cur_gray, (tw, th), interpolation=cv2.INTER_AREA).astype(np.float32)
    w_sm = None
    if weight is not None and len(weight) >= 4:
        w_sm = cv2.resize(np.asarray(weight, np.float32).reshape(-1, 1), (1, th),
                          interpolation=cv2.INTER_AREA).ravel()
        w_sm = np.clip(w_sm, 0.0, 1.0)
    max_s_ds = max(2, int((max_shift - 1) // sc))
    e_2d, s_2d = _pixel_search(sm_a, sm_b, w_sm, max_s_ds)

    cands = []
    if d_ncc is not None:
        cands.append(float(d_ncc))
    cands.append(float(s_prof))
    if d_ph is not None and resp_ph > 0.04:
        cands.append(float(d_ph))
    cands.append(float(s_2d * sc))

    scored = []
    for c in cands:
        sd = int(round(c / sc))
        lo, hi = max(-max_s_ds, sd - 3), min(max_s_ds, sd + 3)
        best = (1e9, sd)
        for s in range(lo, hi + 1):
            e = _pixel_error(sm_a, sm_b, s, w_sm)
            if e < best[0]:
                best = (e, s)
        scored.append((best[0], best[1] * sc))
    if not scored:
        return 0.0, 0.2, 1e9
    scored.sort()
    err2d, s_win = scored[0]

    def _polish(center, err_now):
        """把 1/sc 分辨率给的粗位置，放到原分辨率行剖面上重搜一遍。

        粗搜的候选都是 sc（900px 宽时 = 5px）的整数倍，`_subpixel` 又只能在
        粗值 ±0.6px 内修，真值 6 会被报成 4.4、真值 37 报成 35.4。
        这里在 ±(sc+1) 内用原分辨率剖面找整数位置再做亚像素，
        最后用二维失配兜底：剖面在周期性内容上会锁错格，二维一变差就不用它。
        """
        s_ref, _err_ref = _refine_profile(p_prev, p_cur, center,
                                          rad=max(4, sc + 1), max_shift=max_shift)
        e_ref2d = _pixel_error(sm_a, sm_b, int(round(s_ref / sc)), w_sm)
        # 只允许"几乎不变差"才采用：周期性画面上相邻格的二维残差和正确位置
        # 差不多，放宽到 15% 就等于允许它滑到隔壁格去，几十对一累积图就长了一截。
        if e_ref2d <= err_now * 1.02 + 1e-6:
            return s_ref, min(err_now, e_ref2d), True
        return _subpixel(p_prev, p_cur, int(round(center))), err_now, False

    s_f, err2d, polished = _polish(s_win, err2d)

    alt = next((e for e, s in scored[1:] if abs(s - s_win) > max(3 * sc, 8)), None)
    margin = 0.0
    if alt is not None and alt > 1e-6:
        margin = max(0.0, min(1.0, (alt - err2d) / alt * 3.0))
    conf = 0.35 * float(conf_ncc) + 0.15 * max(0.0, 1.0 - float(np.abs(err2d)) / 30.0) + 0.50 * margin
    if d_ph is not None and abs(d_ph - s_f) <= 3:
        conf = min(1.0, conf + 0.10)
    if polished:
        conf = min(1.0, conf + 0.05)      # 原分辨率复核过
    if abs(s_2d) >= max_s_ds:            # 落在搜索边界，多半是被截断
        conf *= 0.6

    # 共识校正：NCC / 加权剖面 / 相位相关 是三条独立路线，若其中三条都指向
    # 同一个位置（±2.5px），这个位置基本不会错；二维核验是在 1/7 降采样图上
    # 做的，量化误差就能把它拉偏一个格距的零头（实测偏 2~3px，几十对累积
    # 就是"接缝差几十像素"）。
    def _consensus(vals, tol=2.5, need=3):
        vals = sorted(float(v) for v in vals)
        best = None
        for v in vals:
            grp = [x for x in vals if abs(x - v) <= tol]
            if len(grp) >= need and (best is None or len(grp) > len(best)):
                best = grp
        return float(np.median(best)) if best else None

    cons = _consensus(cands)
    if cons is not None and abs(cons - s_f) > 1.5:
        s_cons, err_cons, ok_cons = _polish(cons, err2d)
        if ok_cons:
            s_f, err2d = s_cons, err_cons
            conf = max(conf, 0.72)

    # 周期歧义复核：整幅匹配在"格子长得都一样"的宫格上会锁到相邻格，
    # 错锁位置的二维残差和正确位置几乎相同（margin≈0，靠误差分不出来，
    # 而且降采样后图标细节被抹平，二维核验也没法分辨）。
    # 小块匹配只在 1/2 降采样上做，图标花纹还在，几个块独立投票一致才采信。
    # 只在"确实有歧义"时才算：margin 很小或置信度偏低，否则 25% 的时间白花。
    if margin < 0.30 or conf < 0.62:
        d_blk, n_blk, pk_blk = _block_offset(prev_gray, cur_gray, max_shift)
        if d_blk is not None and n_blk >= 4 and pk_blk >= 0.60:
            if abs(d_blk - s_f) > 16.0:
                s_int = int(round(d_blk))
                s_f = _subpixel(p_prev, p_cur, s_int)
                e_blk = _pixel_error(sm_a, sm_b, int(round(d_blk / sc)), w_sm)
                err2d = min(err2d, e_blk)
                conf = max(conf, 0.62)
    return s_f, max(0.0, min(1.0, conf)), err2d


# ---------------------------------------------------------------- 固定元素


def _std_map(cap, indices, rect, rotate):
    acc = None
    acc2 = None
    n = 0
    for _, frame in _iter_frames(cap, indices, rect, rotate):
        g = cv2.cvtColor(frame, cv2.COLOR_BGR2GRAY).astype(np.float32)
        if acc is None:
            acc = np.zeros_like(g)
            acc2 = np.zeros_like(g)
        acc += g
        acc2 += g * g
        n += 1
    if n < 2:
        return None, None
    mean = acc / n
    var = np.maximum(acc2 / n - mean * mean, 0)
    return np.sqrt(var), mean


def _row_activity(std):
    """把时间维标准差折算成 0~1 的"这一行在动"权重

    固定栏、悬浮按钮、水印所在的行几乎不随时间变化，权重接近 0；
    真正滚动的内容权重接近 1。匹配时用它加权，避免大片静止区把位移拉回 0。
    """
    rows = std.mean(axis=1).astype(np.float32)
    live = rows[rows > 0.5]
    scale = float(np.median(live)) if live.size else 1.0
    # 压缩噪声、轻微闪烁（编码抖动、秒表跳动）不算"在动"，先扣掉一个底噪
    floor = max(1.2, scale * 0.12)
    act = np.clip((rows - floor) / max(scale * 0.45, 1.0), 0.0, 1.0)
    return act.astype(np.float32), rows


def _fixed_bands(std, max_ratio=0.5, tol=0.06):
    """上下全宽固定条（状态栏/标题栏/信息卡/Tab 栏/底部按钮条）

    改法说明：原来从头逐行往下走，遇到第一个"看起来在动"的行就停，
    像录屏左上角每秒跳动的计时器这种二三十行的小元素，会直接让整块
    五六百行的固定卡被漏掉。现在按"累计活动行占比"判定，允许条内
    有少量零星变化。
    """
    h = std.shape[0]
    act, _ = _row_activity(std)
    if act.size == 0:
        return 0, 0
    static = act < 0.18
    if static.mean() > 0.92:        # 整幅都不动：没有滚动，不裁
        return 0, 0
    limit = max(8, int(h * max_ratio))

    def band(seq):
        n = min(limit, len(seq))
        if n <= 0:
            return 0
        frac = np.cumsum(~seq[:n]) / np.arange(1, n + 1)
        ok = np.where(frac <= tol)[0]
        return int(ok[-1]) + 1 if ok.size else 0

    top = band(static)
    bottom = band(static[::-1])
    if top:
        top = int(top + h * 0.005)
    if bottom:
        bottom = int(bottom + h * 0.005)
    if h - top - bottom < 40:       # 裁完没内容了，退回不裁
        return 0, 0
    return top, bottom


def _overlay_mask(std, mean, top, bottom):
    """画面内固定元素：像素几乎不变、内部有可见内容、尺寸像"控件"的连通块

    这里踩过的坑：滚动中的纯色底（黑边、白留白、分隔栏）时间维标准差也是 0，
    只看"不变"会把它们整片当成悬浮元素。一旦被判进去，那些像素永远不写入，
    回填时只能上下拉伸，长图上就会出现"视频里没有的竖条杂色"。
    所以再叠三条硬约束：块内必须有纹理、不能高过半屏、不能是细长竖条。
    """
    h, w = std.shape
    active = std.copy()
    active[:top] = 255.0
    active[h - bottom:] = 255.0
    # 静态 + 非空白：只留下真正压在内容上的悬浮按钮、Banner、水印
    m = ((active < 1.6) & (mean < 235)).astype(np.uint8)
    if m.sum() == 0:
        return None
    m = cv2.morphologyEx(m, cv2.MORPH_OPEN, np.ones((5, 5), np.uint8))
    m = cv2.morphologyEx(m, cv2.MORPH_CLOSE, np.ones((9, 9), np.uint8))
    n, lab, stats, _ = cv2.connectedComponentsWithStats(m, 8)
    keep = np.zeros_like(m)
    area_min = max(60, int(h * w * 0.00005))
    area_max = int(h * w * 0.25)
    for i in range(1, n):
        area = stats[i, cv2.CC_STAT_AREA]
        if area < area_min or area > area_max:
            continue
        bw = stats[i, cv2.CC_STAT_WIDTH]
        bh = stats[i, cv2.CC_STAT_HEIGHT]
        if bw > w * 0.95 and bh > h * 0.9:   # 整屏不动，多半是纯色底
            continue
        if bh > h * 0.55:                    # 高过半屏：是没滚动的内容，不是控件
            continue
        if bw < max(8, int(w * 0.015)) and bh > h * 0.15:   # 细长竖条（边缘/滚动条）
            continue
        if bw > w * 0.9 and bh < max(6, int(h * 0.02)):     # 细横线（分隔线）
            continue
        patch = mean[lab == i]
        if patch.size and float(patch.std()) < 6.0:         # 纯色块：不是按钮/Banner
            continue
        keep[lab == i] = 1
    if keep.mean() > 0.45:
        return None
    keep = cv2.dilate(keep, np.ones((7, 7), np.uint8))
    # 列保护：某一列大半高度都被判成固定元素，等于把整列内容抹掉，
    # 回填只能拉伸；这种情况按"这是内容"处理，放弃该列的掩膜。
    col_ratio = keep.mean(axis=0)
    bad = col_ratio > 0.35
    if bad.any():
        keep[:, bad] = 0
    return keep if keep.any() else None


def _solid_band_cols(img, max_frac=0.30, min_len=4, need=0.86, tol=26, edge_min=38):
    """沿拼接方向"整条同色"的列 = 被逐帧重复拼贴的界面元素。

    播放器黑底、单色进度条、状态栏底色这类东西每帧都钉在同一位置，沿着
    拼接方向看过去颜色几乎不变；而真实内容沿着拼接方向一定在变。所以判据
    只认"这条线自己是不是一路同色"，与它长什么样、什么颜色无关，菜单栏、
    购物车图标、加减号都逃不掉。

    最后再用"切掉的那段与紧邻内容有没有明显色差"做守护：画面自身的纯色
    天空/水面也是一路同色，但紧邻内容颜色相近，不会被误切。
    """
    h, w = img.shape[:2]
    if h < 24 or w < 60:
        return 0, 0
    step = max(1, h // 400)
    s = img[::step].astype(np.int16)
    med = np.median(s, axis=0)                      # 每个"画面行"的代表色
    dif = np.abs(s - med[None]).max(axis=2)
    ratio = (dif <= tol).mean(axis=0)               # 该行有多少比例贴近代表色
    # 界面条常常是"两色拼的"：黑底 + 亮绿进度条、深底 + 浅字标签。这种行的
    # 色板极窄（两种颜色占九成以上），而画卷/网页内容的颜色是散的。
    resp = dif > tol
    med2 = np.zeros_like(med)
    for j in range(w):
        m = resp[:, j]
        if m.any():
            med2[j] = np.median(s[m, j], axis=0)
    dif2 = np.abs(s - med2[None]).max(axis=2)
    ratio2 = ((dif <= tol) | (dif2 <= tol)).mean(axis=0)
    ok = (ratio >= need) | (ratio2 >= 0.92)

    def run(seq, seq_r2, seq_med):
        # 只从边缘往内看 35%。终点取"最后一个界面行"：纯黑（播放器黑边）或
        # 两色高饱和（单色进度条/状态栏底）。这套判据不看形状、不看具体颜色，
        # 只看"这一行有没有内容的色板"；画面自身的青绿水面虽然也一路同色，
        # 但饱和度和"两色"特征对不上，不会被吃掉。
        limit = max(min_len, int(len(seq) * 0.35))
        gap_max = max(3, int(len(seq) * 0.02))
        gap = 0
        best = 0
        for i in range(min(limit, len(seq))):
            m = seq_med[i]
            sat = int(m.max()) - int(m.min())
            is_ui = bool(seq[i]) and (int(m.max()) <= 22 or (seq_r2[i] >= 0.92 and sat >= 80))
            if is_ui:
                gap = 0
                best = i + 1
            else:
                gap += 1
                if gap > gap_max:
                    break
        return best

    lim = max(min_len, int(w * max_frac))
    a = run(ok, ratio2, med)
    b = run(ok[::-1], ratio2[::-1], med[::-1])
    a = min(a, lim) if a >= min_len else 0
    b = min(b, lim) if b >= min_len else 0
    # 界面带的"外沿尾巴"：进度条的刻度竖线、状态栏的抗锯齿边常常细到判不进
    # 同色判据，但确实还压在画面最边上，所以命中后统一再往里让 36 行。
    if a:
        a = min(a + 36, lim)
    if b:
        b = min(b + 36, lim)
    # 守护：除了带里确实有纯黑段（任务栏、播放器黑边这种"一看就是界面"的），
    # 其余都要跟紧邻内容有明显色差才动刀。网页白边与页面白底同色，这一步能
    # 挡住"把正文左右白边当界面切掉"的误伤。
    if a and int(med[:a].max(axis=1).min()) > 22 \
            and int(np.abs(med[a - 1] - med[a]).max()) < edge_min:
        a = 0
    if b and int(med[w - b:].max(axis=1).min()) > 22 \
            and int(np.abs(med[w - b] - med[w - b - 1]).max()) < edge_min:
        b = 0
    return a, b


def _motion_static_mask(cap, pairs, rect, rotate, top, fh, w, step=6, max_pairs=16):
    """压在内容上、形态任意的固定元素（菜单栏 / 购物车图标 / 加减号 / 水印）

    判据只认运动本身，不认某种图形：
      同一段画面里，绝大多数像素按同一个位移 s 在走（滚动、摇拍、移拍），
      而少数像素在屏幕上钉住不动，或者它的运动方向、速度与主体差得很远。
    对一对帧 (a, b) 已知全局位移 s：
      d0 = |a - b|             同位置差：小 ⇒ 这个像素的屏幕位置没变
      ds = |a 平移 s - b|       对齐后差：大 ⇒ 它并不属于"跟着内容滚走"的那部分
    d0 小且 ds 大，就是贴在屏幕上的固定元素；两者投票过半的连成块才对。

    平坦区（纯色底、留白、渐变）也会 d0 小，但 ds 同样小（看不出动没动），
    因此不计票 —— 这正是"只看时间方差"会把整片留白误判成悬浮物的原因。

    pairs: [(帧号a, 帧号b, 位移s)]，s 是 b 相对 a 的滚动量
    """
    if not pairs or fh < 40 or w < 40:
        return None
    if len(pairs) > max_pairs:      # 均匀抽样，别为了几十处控件把整段视频解码两遍
        stride = len(pairs) / float(max_pairs)
        pairs = [pairs[int(i * stride)] for i in range(max_pairs)]
    need = []
    for ia, ib, s in pairs:
        need.extend([ia, ib])
    frames = {}
    try:
        for t, f in _iter_frames(cap, sorted(set(need)), rect, rotate):
            frames[t] = cv2.cvtColor(f[top:top + fh], cv2.COLOR_BGR2GRAY)
    except Cancelled:
        raise
    if len(frames) < 4:
        return None

    votes = np.zeros((fh, w), np.uint16)
    total = np.zeros((fh, w), np.uint16)
    used = 0
    for ia, ib, s in pairs:
        a = frames.get(ia)
        b = frames.get(ib)
        if a is None or b is None or a.shape != b.shape:
            continue
        s = int(s)
        if abs(s) < 6 or abs(s) >= fh - 8:
            continue
        d0 = cv2.absdiff(a, b)
        if s > 0:
            ds = cv2.absdiff(a[s:, :], b[:fh - s, :])
            rows = slice(0, fh - s)
        else:
            k = -s
            ds = cv2.absdiff(a[:fh - k, :], b[k:, :])
            rows = slice(k, fh)
        # 平移对齐在接缝处会引入虚假差异，两端各让两行
        stat = (d0[rows] <= 7) & (ds >= 22)
        votes[rows] += stat.astype(np.uint16)
        total[rows] += 1
        used += 1
    if used < 3:
        return None

    ratio = votes.astype(np.float32) / np.maximum(total, 1).astype(np.float32)
    cand = ((total >= 3) & (ratio >= 0.5)).astype(np.uint8)
    if not cand.any():
        return None
    # 只做闭运算补洞（开关图标中间的白色符号会把连通块劈成两半），
    # 不做开运算：右下角那种两三像素宽的短杠，一开就没了。
    cand = cv2.morphologyEx(cand, cv2.MORPH_CLOSE, np.ones((7, 7), np.uint8))
    # 等间距的小符号（虚线框、标尺刻度、进度虚线）单看每一条都不到面积门限，
    # 会被当噪点清掉。先用横、竖两个方向的长核各自闭一次，把"一排虚线"连成
    # "一条带"，再按尺寸过滤 —— 这也是"永远抹不干净那排绿短杠"的根因。
    ch = cv2.morphologyEx(cand, cv2.MORPH_CLOSE, np.ones((1, 31), np.uint8))
    cv_ = cv2.morphologyEx(cand, cv2.MORPH_CLOSE, np.ones((31, 1), np.uint8))
    cand = np.maximum(ch, cv_)
    n, lab, stats, _ = cv2.connectedComponentsWithStats(cand, 8)
    keep = np.zeros_like(cand)
    area_min = 40
    area_max = int(fh * w * 0.30)
    for i in range(1, n):
        area = int(stats[i, cv2.CC_STAT_AREA])
        if area < area_min or area > area_max:
            continue
        bw = int(stats[i, cv2.CC_STAT_WIDTH])
        bh = int(stats[i, cv2.CC_STAT_HEIGHT])
        if bw > w * 0.92:        # 整幅宽的横条属于"固定栏"，交给 auto_band 整条裁
            continue
        if bh > fh * 0.60 and bw > max(10, w * 0.05):
            # 又高又宽：是没滚动的内容，不是控件。
            # 高而窄（<5% 宽）的整条竖带要放行 —— 横版旋转后它就是窗框/任务栏，
            # 这种整列固定在后面会被整条切掉。
            continue
        if bh < 4 and bw > w * 0.5:      # 细长横线（分隔线/进度条底），抹了会缺一条内容
            continue
        keep[lab == i] = 1
    if not keep.any() or keep.mean() > 0.40:
        return None              # 判得太多说明这一段根本没在滚，宁可不抹
    keep = cv2.dilate(keep, np.ones((5, 5), np.uint8))
    col_ratio = keep.mean(axis=0)
    # 整列几乎全被判固定（>0.85）：这是横贯全宽的固定带，它遮住的内容随滚动
    # 会在别处露出来，可以正常剔除；半固定（0.35~0.85）才危险，多半是内容被
    # 误判，那种情况按列放弃，免得回填时纵向拉伸。
    bad = (col_ratio > 0.35) & (col_ratio <= 0.85)
    if bad.any():
        keep[:, bad] = 0
    return keep if keep.any() else None


# ---------------------------------------------------------------- 主流程


def _scene_cut_start(cap, in_idx, out_idx, rect, rotate, samples=40):
    """找出区间里的镜头切换，把拼接起点挪到"最长的那一段"开头

    录屏常见情形：前十几秒在看相册/聊天，之后才切到要滚动的长页面。
    跨场景拼接必然错位。这里取帧间差异切段，再选跨度最长的一段；
    只有被丢掉的开头不超过全段 45% 时才真的跳。
    """
    n = max(8, min(samples, out_idx - in_idx + 1))
    idxs = [int(in_idx + (out_idx - in_idx) * i / (n - 1)) for i in range(n)]
    prev = None
    cuts = []
    for idx, f in _iter_frames(cap, idxs, rect, rotate):
        g = cv2.resize(cv2.cvtColor(f, cv2.COLOR_BGR2GRAY), (64, 64),
                       interpolation=cv2.INTER_AREA).astype(np.float32)
        if prev is not None and float(np.abs(g - prev).mean()) > 26.0:
            cuts.append(idx)
        prev = g
    if not cuts:
        return in_idx, []
    # 只把"切点全挤在开头、后面一大段连续滚动"的情形当成"先看别的、再切到目标页"。
    # 若切点一路散到后段（翻相册、多页面轮播），说明内容本身就在不断切换，
    # 挑最长段会把用户选的区间砍掉一大截，这里保留整段交给拼接与提示。
    if (cuts[-1] - in_idx) > (out_idx - in_idx) * 0.45:
        return in_idx, cuts
    bounds = [in_idx] + [c for c in cuts if in_idx < c < out_idx] + [out_idx]
    if len(bounds) < 3:
        return in_idx, cuts
    span, start, _end = max((bounds[i + 1] - bounds[i], bounds[i], bounds[i + 1])
                            for i in range(len(bounds) - 1))
    if start <= in_idx:
        return in_idx, cuts
    if (start - in_idx) > (out_idx - in_idx) * 0.45:
        return in_idx, cuts
    return start, cuts


MAX_SECONDS = 300.0      # 单段时长上限（5 分钟），真正卡的是下面的像素预算
MAX_CANVAS_H = 160000    # 单图最长边（行）
MAX_CANVAS_PX = 160000000  # 单图像素总量（约 480MB 画布）


def _budget_h(w):
    """这一宽度下，单图最多允许多少行"""
    return int(min(MAX_CANVAS_H, MAX_CANVAS_PX // max(1, int(w))))


def _days_hint(span_s, want_h, cur_h):
    """按预算反推"缩短到几分钟"——给用户一个能直接照做的数字"""
    if cur_h <= 0:
        return 1
    return max(1, int((span_s * want_h / float(cur_h)) // 60))


def stitch(path, rect, in_sec, out_sec, axis='auto', step=6, max_shift=400,
           conf_thr=0.55, progress=None, cancel=lambda: False, manual=None,
           auto_band=True, auto_overlay=True, max_sec=MAX_SECONDS):
    """
    返回 dict：image / report / elapsed / offsets / size
    manual: {帧号: 额外位移(px)}，用于结果页的人工微调
    auto_band:    是否自动剔除上下固定栏（状态栏/标题栏/底部按钮条）
    auto_overlay: 是否自动抹除压在内容上的固定元素（悬浮按钮/Banner/水印）
    两者独立：只想要固定栏、不想动画面里的按钮时，关后者即可。
    """
    t0 = time.time()
    info = probe(path)
    fps = info['fps'] or 30.0
    total = info['frames']
    in_idx = max(0, int(round(in_sec * fps)))
    out_idx = min(total - 1, int(round(out_sec * fps)))
    if out_idx - in_idx < 4:
        raise ValueError('选区太短，至少需要 5 帧')
    span_s = (out_idx - in_idx) / fps
    if span_s > max_sec + 0.5:
        raise ValueError('片段 %.1f 秒，超过 %d 分钟上限，请先裁剪'
                         % (span_s, int(round(max_sec / 60.0))))

    def tick(v, msg=''):
        # 取消要在这里就断：贴齐、掩膜、回填这些长循环内部都靠 tick 报进度，
        # 只在整个阶段跑完再查一次标志，用户点了取消要干等几十秒（实测最长
        # 一轮 4 分钟素材等了 40 秒以上），看起来就像按钮失灵。
        if cancel():
            raise Cancelled()
        if progress:
            progress(v, msg)

    cap, tmp = open_capture(path)
    try:
        rotate = (axis == 'h')
        if axis == 'auto':
            rotate = _guess_axis(cap, in_idx, out_idx, rect)

        region = rect
        skipped = 0.0
        issues_head = []
        if auto_band:
            cut_start, _cuts = _scene_cut_start(cap, in_idx, out_idx, rect, rotate)
            if cut_start > in_idx:
                skipped = (cut_start - in_idx) / fps
                in_idx = cut_start

        # 第一步：时间维统计
        tick(3, '分析画面…')
        n_stat = int(min(64, max(8, (out_idx - in_idx) // max(1, step))))
        stat_idx = [int(in_idx + (out_idx - in_idx) * i / (n_stat - 1)) for i in range(n_stat)]

        # 横版摇拍：原画面的上下固定带（窗口标题栏、状态栏、任务栏）在转 90° 之后
        # 变成左右两列，按"行"判的固定带根本看不见它们 —— 于是这些整条 UI 会被当成
        # 内容一起拼进去（用户看到的绿色虚线、路径文字就是这么来的）。
        # 所以先按原方向测一次上下带，把它们从选区里切掉，后面全程用窄一点的新选区。
        if rotate and auto_band:
            probe_idx = stat_idx[::max(1, len(stat_idx) // 16)] or stat_idx[:1]
            g_std, _g_mean = _std_map(cap, probe_idx, region, False)
            if g_std is not None:
                g_top, g_bottom = _fixed_bands(g_std)
                x0, y0, x1, y1 = region
                if (g_top or g_bottom) and (y1 - y0) - g_top - g_bottom >= 80:
                    region = (x0, y0 + g_top, x1, y1 - g_bottom)
                    issues_head.append(
                        ('band', in_idx,
                         '横版：原画面上下各有 %d / %d 行固定带（窗框/状态栏），已切掉'
                         % (g_top, g_bottom)))

        std, mean = _std_map(cap, stat_idx, region, rotate)
        if std is None:
            raise ValueError('有效帧不足，无法分析')
        if auto_band:
            top, bottom = _fixed_bands(std)
        else:
            top, bottom = 0, 0
        mask = None          # 悬浮元素掩膜要等位移估出来，才能按"运动一致性"判
        fh = std.shape[0] - top - bottom
        if fh < 40:
            raise ValueError('去除固定条后内容区过小')
        act, _ = _row_activity(std)
        act = act[top:top + fh]
        w_frame = std.shape[1]
        inner_mask = None
        if skipped > 0.5:
            issues_head.append(('cut', in_idx, '开头 %.1f 秒属于另一镜头，已跳过' % skipped))

        # 开头先粗估"这段会拼多长"：只用几帧测速度，超过预算就当场给数字，
        # 不必跑完 15% 的位移估计才报错（5 分钟素材这一段就要几十秒）。
        tick(10, '预估长度…')
        cap_h = _budget_h(w_frame)
        est_h = _precheck_h(cap, in_idx, out_idx, region, rotate, top, fh, fps)
        if est_h and est_h > cap_h * 1.5:
            n_min = _days_hint(span_s, cap_h, int(est_h))
            raise ValueError('超出像素限制（按开头速度粗估约 %d 行，单图上限 %d 行）：'
                             '请缩短视频至 %d 分钟或收缩选区'
                             % (est_h, cap_h, n_min))

        # 第二步：逐帧位移。以上一个"可靠帧"为锚，可靠度不够就跳过该帧，
        # 用后面更远的帧继续对锚 —— 宁可少拼一段，也不把画面错位糊在一起。
        tick(15, '估计位移…')
        eff_shift = max(120, int(max_shift), int(fh * 0.9))
        # 位移上限：超过内容高度 75% 就没多少重叠区了，测出来的多半是
        # 周期性错锁（列表行距、图标行距），宁可判失败也不要按错误位移硬贴。
        s_cap = int(min(eff_shift - 6, max(24, fh * 0.75)))
        attempt = 0
        while True:
            grid = list(range(in_idx, out_idx + 1, max(1, step)))
            if grid[-1] != out_idx:
                grid.append(out_idx)

            offsets = []
            anchors = [grid[0]]
            issues = list(issues_head)
            tilt_pairs = []
            tilt_every = max(1, len(grid) // 8)
            anchor_g = None
            gap = 0
            weak = None
            recent = []                     # 最近几帧灰度，给大位移做交叉验证
            for k, (idx, frame) in enumerate(_iter_frames(cap, grid, region, rotate)):
                g = cv2.cvtColor(frame, cv2.COLOR_BGR2GRAY)[top:top + fh]
                if k % tilt_every == 0 and len(tilt_pairs) < 8:
                    tilt_pairs.append(g[::2, ::2].copy())
                recent.append((idx, g))
                del recent[:-8]
                if anchor_g is None:
                    anchor_g = g
                    weak = (g, 0.0)
                    continue
                span = max(1, idx - anchors[-1])
                s, conf, resid = _match_offset(anchor_g, g, eff_shift, act)
                # 跨度越长允许的误差越大：等价于按帧缩放门槛
                need = conf_thr - min(0.15, 0.02 * (span // max(1, step) - 1))
                # 一次跳超过内容高度 18% 的算大位移，要过下面的连续性检查
                # （周期结构在宽范围搜索里会锁到"隔壁那一格"，一跳好几百像素
                # 而且自相似所以置信度还很高，只能靠时间连续性分辨）。
                big_jump = abs(s) > max(40.0, fh * 0.18)
                # 大位移还要过一道"连续性"关：真滚动在跨度的一半处也能测到
                # 成比例的位移；周期性误锁（锁到隔壁那一格）在半程处测出来是 0。
                # 这是周期图案唯一能自动识别的地方，否则只能靠人眼返工。
                if big_jump and len(recent) >= 2:
                    (i1, g1), (i2, g2) = recent[-2], recent[-1]
                    sp1 = max(1, i2 - i1)
                    cap1 = int(min(fh * 0.45, abs(s) * 0.75 + 8))
                    d1, c1, _ = _match_offset(g1, g2, cap1, act)
                    if c1 >= 0.50:
                        want = abs(d1) * (span / sp1)
                        # 只拦两种极端：半程几乎没动（周期误锁：看到的那一大跳
                        # 其实只是"隔壁那一格"），或半程比全程还远好几倍。
                        # 快速甩动时单帧画面糊成一片，半程本身也测不准，
                        # 阈值放太紧会把真实的翻页和甩动一起杀掉。
                        if want < 3.0 or want > 4.0 * abs(s):
                            issues.append(('conf', idx,
                                           '位移 %dpx 在半程处对不上（%.0fpx），'
                                           '按周期误锁跳过' % (int(abs(s)), want)))
                            s, conf = 0.0, 0.0
                if conf >= need and abs(s) <= s_cap:
                    if manual and idx in manual:
                        s += float(manual[idx])
                    offsets.append(s)
                    anchors.append(idx)
                    anchor_g = g
                    if gap:
                        issues.append(('skip', idx, '中间 %d 帧无法定位，已跳过（该段内容可能缺失）' % gap))
                        gap = 0
                    if s > fh * 0.5:
                        issues.append(('fast', idx, '单帧位移 %dpx 超过内容高度一半' % int(s)))
                    if s < -2:
                        issues.append(('back', idx, '画面出现回退 %dpx' % int(-s)))
                    if conf < conf_thr:
                        issues.append(('conf', idx, '位移置信度 %.2f 偏低' % conf))
                else:
                    gap += 1
                    if weak is not None and conf > weak[1]:
                        weak = (g, conf)
                    if gap >= 6:      # 连续定位失败：先按大位移补一次，再退化为断开
                        s2, conf2, _ = _match_offset(anchor_g, g, eff_shift * 2, act)
                        need2 = 0.50
                        ok2 = True
                        if abs(s2) > max(fh * 0.18, 40.0) and len(recent) >= 2:
                            (i1, g1), (i2, g2) = recent[-2], recent[-1]
                            sp1 = max(1, i2 - i1)
                            cap1 = int(min(fh * 0.45, abs(s2) * 0.75 + 8))
                            d1, c1, _ = _match_offset(g1, g2, cap1, act)
                            if c1 >= 0.50:
                                want = abs(d1) * (span / sp1)
                                if want < 3.0 or want > 4.0 * abs(s2):
                                    ok2 = False
                                    issues.append(('conf', idx,
                                                   '补齐位移 %dpx 在半程处对不上'
                                                   '（%.0fpx），按周期误锁跳过' % (int(s2), want)))
                        if ok2 and conf2 >= need2 and 12 < s2 <= min(eff_shift * 2, fh * 1.2):
                            offsets.append(s2)
                            anchors.append(idx)
                            anchor_g = g
                            issues.append(('skip', idx,
                                           '间隔 %d 帧后按大位移补齐 %dpx' % (gap, int(s2))))
                        else:
                            issues.append(('conf', idx, '连续 %d 帧定位失败，画面在此断开' % gap))
                            offsets.append(0.0)
                            anchors.append(idx)
                            anchor_g = g
                        gap = 0
                        weak = (anchor_g, 0.0)
                if k % 3 == 0:
                    tick(15 + 40 * k / max(1, len(grid)), '估计位移 %d/%d' % (k + 1, len(grid)))

            if not offsets:
                raise ValueError('没有可用的相邻帧对比')
            clipped = sum(1 for s in offsets if abs(s) >= s_cap - 1)
            attempt += 1
            if clipped > len(offsets) * 0.2 and step * 2 <= 24 and attempt < 3:
                step = step * 2        # 相邻帧跨度不够，出现位移截断
                continue
            break
        idxs = anchors

        tick(56, '检测倾角…')
        tilts = []
        for pa, pb in zip(tilt_pairs, tilt_pairs[1:]):
            tilts.append(_tilt_deg(pa, pb))
        max_tilt = max([abs(t) for t in tilts] or [0.0])
        over = sum(1 for t in tilts if abs(t) > 2.0)
        if over >= 2:      # 单帧毛刺不当真
            issues.append(('tilt', idxs[0], '倾角超限 %d 处（最大 %.1f°）' % (over, max_tilt)))

        # 位移离群点剔除：只在本帧邻域"确实有一段稳定运动"时才判异常。
        # 录屏常常是"长时间不动 + 突然甩一屏"，邻域里全是 0 的时候把 380px
        # 当成异常抹平，等于把整段运动抹掉。
        for i in range(len(offsets)):
            lo, hi = max(0, i - 2), min(len(offsets), i + 3)
            nb = [s for s in offsets[lo:hi] if s > 8]
            if len(nb) < 3:
                continue
            med = float(np.median(nb))
            mad = float(np.median(np.abs(np.array(nb) - med)))
            if mad > fh * 0.12:            # 邻域本身就在剧烈变速，不判异常
                continue
            if abs(offsets[i] - med) > max(mad * 4.0, fh * 0.25):
                issues.append(('outlier', idxs[i + 1], '位移异常 %.0fpx 已按邻域修正' % offsets[i]))
                offsets[i] = med

        # 摇拍往左时，转 90° 后整段位移一律为负，"回退"不能按 s<0 判 ——
        # 否则每一帧都被报成"回退"，报告一屏红字却没有任何一处真的错了。
        if offsets:
            neg = sum(1 for s in offsets if s < 0)
            if neg > len(offsets) * 0.6:
                issues = [it for it in issues if it[0] != 'back']
                for i, s in enumerate(offsets):
                    if s > 2:
                        issues.append(('back', idxs[min(i + 1, len(idxs) - 1)],
                                       '画面出现回退 %dpx' % int(s)))

        # 压在内容上的固定元素（菜单栏、购物车/加号按钮、水印、状态小窗…）：
        # 判据是"运动一致性"本身 —— 绝大多数像素按同一位移走，少数像素在屏幕上
        # 钉住不动，或它的运动与主体明显不同。两条路合并：
        #   ① 运动比对（_motion_static_mask）：屏幕没动、但不跟着内容走；
        #   ② 时间方差（_overlay_mask）：整段几乎没变过，兜住"动得太慢"的小控件。
        if auto_overlay:
            pairs = []
            for i, s in enumerate(offsets):
                if i + 1 < len(idxs) and abs(s) >= 6:
                    pairs.append((idxs[i], idxs[i + 1], int(round(s))))
            m_motion = _motion_static_mask(cap, pairs, region, rotate, top, fh, w_frame,
                                           step=step)
            m_static = _overlay_mask(std, mean, top, bottom)
            if m_static is not None:      # 整幅坐标 → 内容区坐标，和运动掩膜对齐
                m_static = m_static[top:top + fh, :]
            if m_motion is not None and m_static is not None:
                mask = np.maximum(m_motion, m_static)
            elif m_motion is not None or m_static is not None:
                mask = m_motion if m_motion is not None else m_static
            if mask is not None:
                inner_mask = mask
                if os.environ.get('V2L_DUMP_MASK'):
                    try:      # 中文路径下 cv2.imwrite 会静默失败，走 imencode
                        _ok, _buf = cv2.imencode('.png', (mask * 255).astype(np.uint8))
                        if _ok:
                            with open(os.environ['V2L_DUMP_MASK'], 'wb') as _f:
                                _f.write(_buf.tobytes())
                    except Exception:      # noqa: BLE001
                        pass
                issues.append(('float', int(idxs[0]),
                               '识别出压在画面上的固定元素（占内容区 %.1f%%），'
                               '这些像素不写入，改用其它帧露出的内容补位'
                               % (100.0 * float(mask.mean()))))

        # 悬浮按钮（右下角"+"、客服气泡、回到顶部）是"帧内位置固定"的鲜色块，
        # 它随页面滚动时只做小幅位移，每帧都会被贴一次，几十帧后叠成一串。
        # 时间方差抓不到（底下内容在动），这里改用"横向位置 + 尺寸 + 颜色"投票
        # 在整段里认出它，再逐帧精确定位、当帧不写（让别的帧把这块内容补上）。
        tpls = []
        if auto_overlay:
            cum_chk = [0.0]
            for s in offsets:
                cum_chk.append(cum_chk[-1] + s)
            pos_map = {idxs[i]: cum_chk[i] for i in range(len(idxs))}
            tpls = _float_btn_scan(cap, idxs, region, rotate, top, fh,
                                   w=std.shape[1], pos=pos_map)

        # 第三步：按覆盖率粘贴
        tick(62, '拼接中…')
        cum = [0.0]
        for s in offsets:
            cum.append(cum[-1] + s)
        shift = -min(cum) if min(cum) < 0 else 0.0
        base = [c + shift for c in cum]
        # 位移可以为负（往回滚），base 就不再单调，画布高度必须按最大值算，
        # 否则"先滚下去很多、再回滚一点"的长图会被末尾位置截短。
        H = int(math.ceil(max(base) + fh)) + int(fh * 0.3) + 2    # 留出贴齐修正的余量
        w = std.shape[1]
        # 画布是 uint8 三通道 + 一张 bool 覆盖图，另有逐行剖面/边缘/有效标记。
        # 只限高度会让 4K 宽的图直接吃满内存（1080×120000 光画布就 371MiB），
        # 这里按总像素给预算，超了就在动手分配之前报错。
        # 单图上限做在程序内部（界面不再让用户调"切片高度"）。
        cap_h = _budget_h(w)
        if H > cap_h:
            n_min = _days_hint(span_s, cap_h, H)
            raise ValueError('超出像素限制（预计 %d×%d，单图上限 %d 行）：'
                             '请缩短视频至 %d 分钟或收缩选区' % (w, H, cap_h, n_min))

        canvas = np.zeros((H, w, 3), np.uint8)
        cover = np.zeros((H, w), bool)
        cprof = np.zeros(H, np.float32)      # 画布逐行亮度
        cedge = np.zeros(H, np.float32)      # 画布逐行边缘能量
        cvalid = np.zeros(H, bool)

        def snap(pos, fprof, fedge):
            """把这一帧往画布上"贴齐"，返回 (位置, 该位置的失配, 原位置失配)"""
            best = (1e9, pos)
            e0 = None
            rad = 120
            for d in range(-rad, rad + 1, 2):
                p = pos + d
                if p < 0 or p + fh > H:
                    continue
                rows = cvalid[p:p + fh]
                if rows.sum() < fh * 0.25:
                    continue
                cp = cprof[p:p + fh]
                ce = cedge[p:p + fh]
                wgt = np.minimum(ce, fedge)
                tot = float(wgt[rows].sum())
                if tot <= 0:
                    continue
                e = float((np.abs(cp - fprof)[rows] * wgt[rows]).sum() / tot)
                if d == 0:
                    e0 = e
                if e < best[0]:
                    best = (e, p)
            if e0 is None:
                return pos, None, None
            # 只有明显改善才动位置，避免把原本对齐的画面推歪
            if best[1] != pos and best[0] <= e0 * 0.85:
                return best[1], best[0], e0
            return pos, e0, e0

        painted = 0
        dropped = 0
        btn_cut = 0
        dropped_idx = []
        dbg = []
        last_f = last_fprof = last_fedge = None
        last_idx = 0
        pad_total = 0
        for k, (idx, frame) in enumerate(_iter_frames(cap, idxs, region, rotate)):
            f = frame[top:top + fh, :]
            est = int(round(base[k]))
            # 只对"最后 8% 的帧"开口：镜头摇到末尾减速、甚至倒回一点点时，
            # 累积位移会把这一帧算到画布顶端之外，原来 max(0, ...) 把它按在顶部，
            # 而顶部早被写满，末尾那段新内容一行都写不进去（实测富春山居图末尾
            # 少 262px，正是"文字题记缺一列字"）。中段的负值不能开口 ——
            # 那是镜头回摇、画面重复经过，再拼一遍就会把长图拉成两倍。
            if (est < 0 and pad_total < fh and not _NO_PAD
                    and k >= len(idxs) * 0.92
                    and float(sum(offsets[-6:])) <= 0.0):
                pad = min(-est, fh - pad_total)
                canvas = np.concatenate(
                    [np.zeros((pad, canvas.shape[1], 3), np.uint8), canvas], axis=0)
                cover = np.concatenate([np.zeros((pad, cover.shape[1]), bool), cover], axis=0)
                cprof = np.concatenate([np.zeros(pad, np.float32), cprof])
                cedge = np.concatenate([np.zeros(pad, np.float32), cedge])
                cvalid = np.concatenate([np.zeros(pad, bool), cvalid])
                H += pad
                pad_total += pad
                base = [b + pad for b in base]
                est += pad
            pos = max(0, min(H - fh, est))
            gray_f = cv2.cvtColor(f, cv2.COLOR_BGR2GRAY)
            fprof = _row_profile(gray_f)
            fedge = _edge_rows(gray_f)
            if painted:
                pos, e_best, e0 = snap(pos, fprof, fedge)
                # 和已有画布怎么都对不上（失配过大），这一帧直接放弃，不往图上糊
                if e_best is not None and e_best > 14.0:
                    dropped += 1
                    if len(dropped_idx) < 40:
                        dropped_idx.append((int(idx), float(e_best)))
                    continue
                delta = pos - est
                if delta:      # 与画布贴齐的修正量传递到后续帧，避免一错到底
                    base = [b + delta if i >= k else b for i, b in enumerate(base)]
            band = canvas[pos:pos + fh]
            cov = cover[pos:pos + fh]
            write = ~cov
            if inner_mask is not None:
                write &= (inner_mask == 0)
            band[write] = f[write]
            cov |= write
            rows_written = np.where(write.any(axis=1))[0]
            if len(rows_written):
                cp = cprof[pos:pos + fh]
                ce = cedge[pos:pos + fh]
                cv_ = cvalid[pos:pos + fh]
                cp[rows_written] = fprof[rows_written]
                ce[rows_written] = fedge[rows_written]
                cv_[rows_written] = True
            painted += 1
            last_f, last_fprof, last_fedge, last_idx = f, fprof, fedge, int(idx)
            if _DBG_TAIL:
                dbg.append((int(idx), est, int(pos), int(len(rows_written))))
                del dbg[:-24]
            if k % 3 == 0:
                tick(62 + 33 * k / max(1, len(idxs)), '粘贴 %d/%d' % (k + 1, len(idxs)))

        # 末尾补尾：镜头减速到停的那一两秒，位移估计会给出零到几像素的抖动，
        # 最后一帧的 base 被贴齐修正推到 0 甚至负值，`max(0, ...)` 就把它按在画布
        # 顶端 —— 而画布顶端早被写满，于是"最后还有一段新内容"一行都写不进去。
        # 用户看到的"文字题记最左一列字缺失"（实测 262px）就是这段。
        # 这里单独拿最后一帧和画布顶端做一次允许越界的对齐，真要几行就补几行，
        # 对不上（回摇到旧内容、镜头彻底停住）就什么都不做。
        # 只有"后段位移为负"这一支（画布顶端才是时间更晚的一侧）才需要补；
        # 位移为正时 H 已按 max(base)+fh 预留，末帧本来就有位置可写。
        if (last_f is not None and painted > 4
                and (not offsets or float(sum(offsets[-6:])) <= 0.0)):
            best_e, best_p = 1e9, 0
            for p in range(-(fh - 8), 1):
                ov = fh + p                       # 画布 0..ov 与本帧尾段重叠
                if ov < fh * 0.5:
                    break
                rows = cvalid[0:ov]
                if rows.sum() < ov * 0.25:
                    continue
                fp = last_fprof[-p:-p + ov]
                fe = last_fedge[-p:-p + ov]
                wgt = np.minimum(cedge[0:ov], fe)
                tot = float(wgt[rows].sum())
                if tot <= 0:
                    continue
                e = float((np.abs(cprof[0:ov] - fp)[rows] * wgt[rows]).sum() / tot)
                if e < best_e:
                    best_e, best_p = e, p
            if best_p < 0 and best_e <= 14.0:
                pad = -best_p
                canvas = np.concatenate(
                    [np.zeros((pad, canvas.shape[1], 3), np.uint8), canvas], axis=0)
                cover = np.concatenate([np.zeros((pad, cover.shape[1]), bool), cover], axis=0)
                cprof = np.concatenate([np.zeros(pad, np.float32), cprof])
                cedge = np.concatenate([np.zeros(pad, np.float32), cedge])
                cvalid = np.concatenate([np.zeros(pad, bool), cvalid])
                H += pad
                canvas[0:pad] = last_f[0:pad]
                cprof[0:pad] = last_fprof[0:pad]
                cedge[0:pad] = last_fedge[0:pad]
                cvalid[0:pad] = True
                cover[0:pad] = True
                issues.append(('tail', last_idx,
                               '末尾还有 %dpx 画面没位置可放（镜头停住前位移被估成回退），'
                               '已按最后一帧补到长图顶端' % pad))

        # 被贴齐阶段放弃的帧必须进报告：原来只累加了一个局部变量，
        # 于是"某几帧整帧没贴上去"的长图照样能报绿色通过。
        if _DBG_TAIL:
            _nz0 = np.where(cover.any(axis=1))[0]
            print('[tail] H=%d used=%d fh=%d last=%s' %
                  (H, (int(_nz0[-1]) + 1) if _nz0.size else 0, fh, dbg[-6:]))
        if dropped:
            pct = 100.0 * dropped / max(1, len(idxs))
            issues.append(('drop', dropped_idx[0][0] if dropped_idx else idxs[0],
                           '贴齐阶段 %d 帧（%.0f%%）与已拼内容对不上被整帧放弃，'
                           '长图可能缺内容' % (dropped, pct)))
            for fi, fe in dropped_idx[:20]:
                issues.append(('drop', fi, '帧 %d 与画布失配 %.1f，已放弃该帧' % (fi, fe)))
        if cancel():
            raise Cancelled()

        # 第四步：回填空洞（先按实际覆盖裁掉末尾预留的余量，避免把余量算成空洞）
        tick(95, '回填空洞…')
        nz = np.where(cover.any(axis=1))[0]
        if len(nz):
            # 首尾都要裁：原来只裁尾巴，长图顶上那段"没拼上任何东西"的行
            # 会被回填逻辑当成"内部空洞"，直接复制下一整行撑满 —— 用户看到的
            # 就是末尾题记最左侧那一列字被拉成一条糊带（实测约 70~200 行）。
            # 那段内容本来就没有对应画面（镜头停住后新内容再也没滚进来），
            # 与其伪造一条重复，不如老实裁掉。
            ratio = cover.mean(axis=1)
            end = int(nz[-1]) + 1                  # 尾巴裁到最后一个覆盖行
            hit = np.where(ratio[:end] >= 0.5)[0]
            start = min(int(hit[0]), fh) if hit.size else 0
            if end - start >= 16:
                canvas = canvas[start:end]
                cover = cover[start:end]
        holes = int((~cover).sum())
        if holes:
            # 回填按"同列最近的有效像素"来做，而不是一律拿上一行或者白色顶上：
            # 第一行没覆盖就直接 255，会在长图上留下一根根白竖条（用户看到的
            # "视频里没有的列间杂色"就是这么来的）。
            # 按列分块处理：整幅 int32 索引（last/nxt 各一份、再加 where 的两个
            # 结果）在 4K 宽的长图上要 3GB 上下，分块后每块只占一小片。
            hh, ww = canvas.shape[:2]
            for c0 in range(0, ww, 512):
                if cancel():
                    raise Cancelled()
                c1 = min(ww, c0 + 512)
                cov = cover[:, c0:c1]
                if cov.all():
                    continue
                blk = canvas[:, c0:c1]
                rows_i = np.arange(hh, dtype=np.int32)[:, None]
                last = np.maximum.accumulate(np.where(cov, rows_i, np.int32(-1)), axis=0)
                rr, cc = np.where((~cov) & (last >= 0))
                if len(rr):
                    blk[rr, cc] = blk[last[rr, cc], cc]
                    cov[rr, cc] = True
                nxt = np.minimum.accumulate(np.where(cov, rows_i, np.int32(hh))[::-1],
                                            axis=0)[::-1]
                rr, cc = np.where((~cov) & (nxt < hh))
                if len(rr):
                    blk[rr, cc] = blk[nxt[rr, cc], cc]
                    cov[rr, cc] = True
                rr, cc = np.where(~cov)          # 整列都没覆盖（极端情况）填白
                if len(rr):
                    blk[rr, cc] = 255
                cover[:, c0:c1] = cov

        img = canvas
        # 整列几乎全固定在屏幕上（>85% 高度都钉住）：横版旋转后这就是被转成
        # "侧边"的整条 UI —— 任务栏、播放器状态栏、窗口边。它遮住的不是内容，
        # 而是整条占位，抹不如切：直接从长图两侧切掉（等同手动框选时裁掉那几行）。
        cut_l = cut_r = 0
        if mask is not None:
            colr = mask.mean(axis=0)
            n_col = int(len(colr))
            lim = max(4, int(n_col * 0.15))

            def edge_cut(seq):
                """靠边那一段里，连续"大半列都钉住"的带有多宽（0 = 没有）

                任务栏/状态栏的外沿常有几列抗锯齿没被判进来，所以不能要求
                从第 0 列就满格：先在靠边的 15% 宽度里找峰值，再向后顺延。
                """
                head = seq[:lim]
                if head.size == 0 or float(head.max()) < 0.6:
                    return 0
                q = float(head.max()) * 0.7
                i = int(np.argmax(head))
                end = -1
                while i < n_col and seq[i] > q:
                    end = i
                    i += 1
                return end + 1 if end >= 0 else 0

            cut_l = edge_cut(colr)
            cut_r = edge_cut(colr[::-1])
            # 再往里让 22 行：任务栏/状态栏外沿常有一两条抗锯齿的浅色边，
            # 不判进掩膜却实打实拼在长图上（一条淡蓝横带）。
            if cut_l:
                cut_l = min(cut_l + 22, n_col // 3)
            if cut_r:
                cut_r = min(cut_r + 22, n_col // 3)
            if cut_l + cut_r >= n_col // 3:
                cut_l = cut_r = 0
            if (cut_l or cut_r) and img.shape[1] - cut_l - cut_r > 40:
                img = img[:, cut_l: img.shape[1] - cut_r].copy()
                cover = cover[:, cut_l: cover.shape[1] - cut_r]
                holes = int((~cover).sum())
                issues.append(('band', int(idxs[0]),
                               '横版：两侧各有 %d / %d 列整条钉在屏幕上（任务栏/状态栏一类），'
                               '已从长图切掉' % (cut_l, cut_r)))
        # 固定带切完，再顺着边缘把"沿拼接方向整条同色"的 UI 带切掉。任务栏上下
        # 常连着播放器黑底、单色进度条（横版摇拍时它们被逐帧重复拼贴，在长图上
        # 就是一条贯穿全宽的绿线或黑带）——那是界面，不是内容，同样"抹不如切"。
        #
        # 只在横版做：竖版长图的宽度就是画面宽度，左右两侧是页面自身的底色，
        # 剪了会把正文一起切掉（实测用户素材 577 宽被切到 444）；竖版底部的
        # 固定条交给上面按运动一致性判的 _fixed_bands 处理，不再叠这一刀。
        if auto_band and rotate:
            sc_l, sc_r = _solid_band_cols(img)
            if (sc_l or sc_r) and img.shape[1] - sc_l - sc_r > 60:
                img = img[:, sc_l: img.shape[1] - sc_r].copy()
                cover = cover[:, sc_l: cover.shape[1] - sc_r]
                holes = int((~cover).sum())
                issues.append(('band', int(idxs[0]),
                               '内容区外的界面色带（播放器黑底或单色进度条一类）'
                               '已切掉 %d / %d 行' % (sc_l, sc_r)))
        # 悬浮按钮的清理放在画布定型之后：长图上"同一列重复出现"是它独有的
        # 特征，在这里判断比逐帧判断可靠得多，也因此不会误伤正常内容。
        btn_cut = 0
        btn_tpl = None
        if auto_overlay and tpls:
            # 候选模板逐个到长图上"验货"：只有真的在同一列重复出现、
            # 命中 ≥3 处的才动刀，命中最多者胜出。内容模板拿不到这种重复。
            best_n = 0
            best_img = None
            for t in tpls:
                try:
                    cand_img, cnt = _wipe_float_btn(img, t)
                except Exception:
                    continue
                if cnt > best_n:
                    best_n, best_img, btn_tpl = cnt, cand_img, t
            if best_n >= 3 and best_img is not None:
                img = best_img
                btn_cut = best_n
                issues.append(('float', int(idxs[0]),
                               '识别到固定的鲜色悬浮按钮（横向 x≈%d，%d/%d 帧命中），'
                               '长图上清掉 %d 处重影' % (int(btn_tpl['xc']),
                                                   btn_tpl['hits'], btn_tpl['probe'],
                                                   btn_cut)))
        if rotate:
            img = cv2.rotate(img, cv2.ROTATE_90_COUNTERCLOCKWISE)

        report = _build_report(issues, offsets, fh, holes, cover.size, max_tilt, mask)
        report['overlay_px'] = int(mask.sum()) if mask is not None else 0
        report['float_btn'] = {'hits': btn_cut, 'frames': painted,
                               'template': btn_tpl is not None}
        tick(100, '完成')
        return {
            'image': img,
            'report': report,
            'elapsed': time.time() - t0,
            'offsets': offsets,
            'indexes': idxs,
            'info': info,
            'rotate': rotate,
            'bands': (top, bottom),
        }
    finally:
        cap.release()
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)


def _precheck_h(cap, in_idx, out_idx, rect, rotate, top, fh, fps, span=1.0):
    """用开头约 1 秒的位移粗略估算整段会拼多长（只解码 5 帧）

    只用来"提前叫停"明显超预算的素材，估高估低都不影响正式拼接，
    所以宽松处理：估不准（静止、抖得厉害）就返回 None，让后面精确判。
    """
    n = int(max(2, min(out_idx - in_idx, round(span * fps))))
    idxs = [min(out_idx, in_idx + int(round(n * i / 4.0))) for i in range(5)]
    gs = []
    for _t, f in _iter_frames(cap, idxs, rect, rotate):
        gs.append(cv2.cvtColor(f[top:top + fh], cv2.COLOR_BGR2GRAY))
    if len(gs) < 3:
        return None
    s, conf, _ = _match_offset(gs[0], gs[-1], max(120, int(fh * 0.9)))
    dt = (idxs[-1] - idxs[0]) / max(1e-6, fps)
    if conf < 0.45 or s <= 3 or dt <= 0:
        return None
    return int(abs(s) / dt * ((out_idx - in_idx) / fps) + fh)


def _guess_axis(cap, in_idx, out_idx, rect):
    """判方向：真滚动的那一侧位移会稳定累加，另一侧只是抖动

    原来只比"一对帧的残差"，摇拍稍带一点上下晃动，竖向就能测出几个像素、
    残差还更好看，于是把横版摇拍判成竖轴 —— 长图退化成一张帧（用户看到的
    "只有 812 行、内容没拼上"）。现在改成三个点各累计一小段位移（带符号，
    抖动会正负抵消），取绝对值最大的一侧。
    """
    def total(idxs, rot):
        grays = [cv2.cvtColor(f, cv2.COLOR_BGR2GRAY)
                 for _t, f in _iter_frames(cap, idxs, rect, rot)]
        if len(grays) < 2:
            return None
        tot = 0.0
        for a, b in zip(grays, grays[1:]):
            s, conf, _r = _match_offset(a, b, 400)
            if conf >= 0.35:
                tot += s
        return tot

    span = out_idx - in_idx
    best = None
    for frac in (0.0, 0.34, 0.67):
        base = in_idx + int(span * frac)
        idxs = sorted(set(min(out_idx, base + k) for k in (0, 3, 6, 9)))
        if len(idxs) < 3:
            continue
        for axis, rot in (('v', False), ('h', True)):
            t = total(idxs, rot)
            if t is None:
                continue
            if best is None or abs(t) > abs(best[1]):
                best = (axis, t)
    if best is None or abs(best[1]) < 4.0:
        return False
    return best[0] == 'h'


def _color_blocks(f, r_lo, r_hi):
    """找出画面里的"鲜色圆块"（悬浮按钮、圆形图标一类）

    选块半径用距离变换的内切半径，而不是外接框：悬浮按钮常和旁边的
    彩色条、量角印章连成一片，外接框会胖到 1.6 倍以上、直接过不了长宽比；
    而内切半径只由"该点到非鲜色像素的最近距离"决定，圆心处稳定等于按钮半径。
    返回 [(cx, cy, r, hue, area), ...]。
    """
    hsv = cv2.cvtColor(f, cv2.COLOR_BGR2HSV)
    m = ((hsv[:, :, 1] > 150) & (hsv[:, :, 2] > 120)).astype(np.uint8)
    if not m.any():
        return []
    # 按钮中间常有白色图标、按钮旁边常有彩色条贴着它：先闭运算把图标洞填实，
    # 再开运算切断与邻居的细连接，剩下的才是"实心圆/圆角块"，
    # 内切半径才等于按钮半径（否则量到的是被图标挖空后的环厚，永远对不上）。
    k = int(max(9, round(f.shape[1] * 0.050)))
    if k % 2 == 0:
        k += 1
    kern = np.ones((k, k), np.uint8)
    m = cv2.morphologyEx(m, cv2.MORPH_CLOSE, kern)
    m = cv2.morphologyEx(m, cv2.MORPH_OPEN, kern)
    if not m.any():
        return []
    half = (k - 1) / 2.0
    dt = cv2.distanceTransform(m, cv2.DIST_L2, 5)
    n, lab, stats, _ = cv2.connectedComponentsWithStats(m, 8)
    hs = hsv[:, :, 0]
    out = []
    for i in range(1, n):
        mask_i = (lab == i)
        if not mask_i.any():
            continue
        rmax = float(dt[mask_i].max())
        r_eff = rmax + half          # 形态学削掉的边缘要补回来
        if r_eff < r_lo or r_eff > r_hi:
            continue
        ys, xs = np.where(mask_i & (dt >= rmax * 0.92))
        if not len(xs):
            continue
        out.append((float(xs.mean()), float(ys.mean()), r_eff,
                    float(np.median(hs[mask_i])), int(stats[i, cv2.CC_STAT_AREA])))
    return out


def _float_btn_scan(cap, idxs, rect, rotate, top, fh, w, pos=None, max_probe=64):
    """预扫描"帧内位置固定"的鲜色悬浮按钮，返回候选模板列表（可能为空）

    三层过滤：
    1. 鲜色圆块 + 内切半径（排除细长色条、大片天空）；
    2. 帧内静止比 —— 悬浮按钮固定在屏幕上，滚动时最多上下滑一点避让；
       而照片里的天空、圆形印章会跟着页面整体滚动，一眼就能分开；
    3. 只有画面右半边的候选才算（悬浮按钮几乎都贴右下角）。
    剩下的簇各裁一张平均图当模板，交给长图阶段用"同列重复出现"做最终确认 ——
    这一步才是真正决定性的：内容永远不会在同一列反复出现同一图案。
    """
    if len(idxs) < 6:
        return []
    n = min(max_probe, len(idxs))
    pick = sorted(set(int(round(i * (len(idxs) - 1) / float(max(1, n - 1))))
                      for i in range(n)))
    probe = [idxs[i] for i in pick]
    r_lo = max(9.0, w * 0.020)
    r_hi = max(r_lo + 1.0, w * 0.17)

    cands = []
    nf = 0
    for idx, frame in _iter_frames(cap, probe, rect, rotate):
        nf += 1
        for bb in _color_blocks(frame[top:top + fh], r_lo, r_hi):
            cands.append((idx,) + bb)
    if nf < 4 or len(cands) < 3:
        return []
    need = max(3, int(round(nf * 0.06)))

    def _static_ratio(grp):
        if not pos:
            return 1.0
        g = sorted(grp, key=lambda c: c[0])
        ratios = []
        for a, b in zip(g, g[1:]):
            sa, sb = pos.get(a[0]), pos.get(b[0])
            if sa is None or sb is None:
                continue
            span = abs(sb - sa)
            if span < 40.0:            # 跨度太小，检测抖动就够淹没比值
                continue
            ratios.append(abs(b[2] - a[2]) / span)
        if not ratios:
            return 0.0
        return 1.0 - min(1.0, float(np.median(ratios)))

    groups = []
    for c in cands:
        cx, r = c[1], c[3]
        if cx < w * 0.45:              # 悬浮按钮几乎都贴右下角
            continue
        tol_x = max(9.0, r * 0.60)
        grp = [d for d in cands
               if abs(d[1] - cx) <= tol_x and abs(d[3] - r) <= r * 0.28]
        if len(set(g[0] for g in grp)) < need:
            continue
        if _static_ratio(grp) < 0.60:  # 跟着内容一起滚，不是浮层
            continue
        groups.append(grp)
    if not groups:
        return []
    groups.sort(key=lambda g: -len(set(x[0] for x in g)))
    uniq = []
    for g in groups:
        mx = float(np.median([d[1] for d in g]))
        mr = float(np.median([d[3] for d in g]))
        if any(abs(mx - u[0]) < 26.0 and abs(mr - u[1]) < 14.0 for u in uniq):
            continue
        uniq.append((mx, mr, g))
        if len(uniq) >= 6:
            break

    def _make_patch(grp, xc, rr):
        cyd = {}
        for g in grp:
            cyd.setdefault(g[0], g[2])
        want = sorted(cyd)[:8]
        boxes = []
        for idx, frame in _iter_frames(cap, want, rect, rotate):
            ff = frame[top:top + fh]
            cy = cyd.get(idx)
            if cy is None:
                continue
            wx0 = int(max(0, xc - rr * 1.35))
            wx1 = int(min(ff.shape[1], xc + rr * 1.35))
            wy0 = int(max(0, cy - rr * 1.35))
            wy1 = int(min(ff.shape[0], cy + rr * 1.35))
            win = ff[wy0:wy1, wx0:wx1]
            if win.size == 0:
                continue
            hsvw = cv2.cvtColor(win, cv2.COLOR_BGR2HSV)
            mw = ((hsvw[:, :, 1] > 150) & (hsvw[:, :, 2] > 120)).astype(np.uint8)
            k2 = int(max(9, round(win.shape[1] * 0.10)))
            if k2 % 2 == 0:
                k2 += 1
            kn = np.ones((k2, k2), np.uint8)
            mw = cv2.morphologyEx(mw, cv2.MORPH_CLOSE, kn)
            mw = cv2.morphologyEx(mw, cv2.MORPH_OPEN, kn)
            nn, _ll, st, _ct = cv2.connectedComponentsWithStats(mw, 8)
            if nn < 2:
                continue
            bi = 1 + int(np.argmax(st[1:, cv2.CC_STAT_AREA]))
            bx = int(st[bi, cv2.CC_STAT_LEFT])
            by = int(st[bi, cv2.CC_STAT_TOP])
            bw2 = int(st[bi, cv2.CC_STAT_WIDTH])
            bh2 = int(st[bi, cv2.CC_STAT_HEIGHT])
            if bw2 < rr * 0.9 or bh2 < rr * 0.9:
                continue
            if bw2 > rr * 2.8 or bh2 > rr * 2.8:
                continue
            boxes.append(win[by:by + bh2, bx:bx + bw2])
        if len(boxes) >= 2:
            tbw = int(np.median([b.shape[1] for b in boxes]))
            tbh = int(np.median([b.shape[0] for b in boxes]))
            if tbw >= 8 and tbh >= 8:
                acc = np.zeros((tbh, tbw, 3), np.float32)
                for b in boxes:
                    acc += cv2.resize(b, (tbw, tbh),
                                      interpolation=cv2.INTER_AREA).astype(np.float32)
                return (acc / len(boxes)).astype(np.uint8)
        # 紧致框没取到（按钮被别的元素割开），退回"以圆心为中心的方框"
        side = int(round(rr * 1.9))
        if side % 2 == 0:
            side += 1
        acc = None
        cnt = 0
        for idx, frame in _iter_frames(cap, want, rect, rotate):
            ff = frame[top:top + fh]
            cy = cyd.get(idx)
            if cy is None:
                continue
            x0 = int(round(xc - side / 2.0))
            y0 = int(round(cy - side / 2.0))
            if x0 < 0 or y0 < 0 or x0 + side > ff.shape[1] or y0 + side > ff.shape[0]:
                continue
            one = ff[y0:y0 + side, x0:x0 + side].astype(np.float32)
            acc = one if acc is None else acc + one
            cnt += 1
        if acc is None:
            return None
        return (acc / max(1, cnt)).astype(np.uint8)

    out = []
    for (mx, mr, grp) in uniq:
        patch = _make_patch(grp, mx, mr)
        if patch is None:
            continue
        hues = np.array([g[4] for g in grp], np.float32) * (2.0 * np.pi / 180.0)
        mean_ang = float(np.angle(np.exp(1j * hues).mean()))
        hue = (mean_ang * 180.0 / (2.0 * np.pi)) % 180.0
        out.append({'xc': mx, 'r': mr, 'hue': float(hue), 'patch': patch,
                    'hits': len(set(g[0] for g in grp)), 'probe': nf})
    return out


def _wipe_float_btn(img, tpl):
    """在拼好的长图上清掉"反复贴出来的悬浮按钮"

    判据是"同一列、同一尺寸、多次与模板高度相似"——这是浮动按钮在长图上
    独有的排列（正常内容里长得像的图案不可能既同列又反复同尺寸出现）。
    命中不足 3 处、或横向不在同一列，就一律不动：宁可留着，也不误抹内容。
    """
    patch = tpl.get('patch') if tpl else None
    if patch is None:
        return img, 0
    H, W = img.shape[:2]
    ph, pw = patch.shape[:2]
    if ph < 12 or pw < 12 or H < ph * 2 or W < pw * 2:
        return img, 0
    x0 = int(max(0, tpl['xc'] - pw * 1.80))
    x1 = int(min(W, tpl['xc'] + pw * 1.80))
    if x1 - x0 < pw:
        return img, 0
    sc = 0.5
    roi = cv2.resize(img[:, x0:x1], None, fx=sc, fy=sc, interpolation=cv2.INTER_AREA)
    tp = cv2.resize(patch, None, fx=sc, fy=sc, interpolation=cv2.INTER_AREA)
    th, tw = tp.shape[:2]
    if roi.shape[0] < th or roi.shape[1] < tw:
        return img, 0
    res = cv2.matchTemplate(roi, tp, cv2.TM_CCOEFF_NORMED)
    ys, xs = np.where(res >= 0.62)
    if not len(ys):
        return img, 0
    order = np.argsort(-res[ys, xs])
    keep = []
    for i in order:
        y, x = int(ys[i]), int(xs[i])
        if any(abs(y - ky) <= th * 0.55 and abs(x - kx) <= tw * 0.55 for ky, kx in keep):
            continue
        keep.append((y, x))
        if len(keep) >= 80:
            break
    if len(keep) < 3:
        return img, 0
    kxs = np.array([k[1] for k in keep], np.float32)
    if kxs.max() - kxs.min() > max(6.0, tw * 0.40):   # 不在同一列：更像内容巧合
        return img, 0
    rects = []
    for (y, x) in keep:
        bx = int(round(x / sc)) + x0
        by = int(round(y / sc))
        rects.append((bx, by, bx + pw, by + ph))
    return erase_rects(img, rects, mode='fill'), len(rects)


def _build_report(issues, offsets, fh, holes, total, max_tilt, mask):
    first = {}
    for k, _, m in issues:
        if k not in first:
            first[k] = m
    backward = sum(1 for s in offsets if s < -2)
    speed = float(np.mean(offsets)) if offsets else 0.0
    # 'float'（剔除悬浮元素）与 'band'（切掉整条固定栏）都是正常处理结果，
    # 不算异常，不升 warn
    level = 'warn' if any(k not in ('float', 'band') for k in first) else 'ok'
    reasons = []
    for key in ('drop', 'cut', 'tilt', 'conf', 'skip', 'fast', 'back', 'outlier',
                'float', 'band'):
        if key in first:
            reasons.append(first[key])
    if holes > total * 0.02:
        level = 'warn'
        reasons.append('空洞占比 %.1f%%' % (100.0 * holes / max(1, total)))
    return {
        'level': level,
        'reasons': reasons,
        'issues': issues,
        'avg_shift': speed,
        'backward': backward,
        'holes': holes,
        'overlay_masked': bool(mask is not None),
    }


# ---------------------------------------------------------------- 导出


def erase_rects(img, rects, mode='fill', bg=None):
    """结果图上做补救性局部处理（结果窗里框选一块后调用）。

    mode='fill'：用框外邻近像素的中位色把框内抹掉——去掉一小块残留、
                 重影、错位文字条最常用，白底页面即填白。
    mode='cut' ：把框覆盖的整行区间整段切掉，上下接合。用来删掉被重复
                 拼进去的一整段内容。一次只处理一个框（切完坐标会变）。

    rects 里每个元素是 (x0, y0, x1, y1)，单位是原图像素。
    """
    out = img.copy()
    for i, r in enumerate(rects or []):
        try:
            x0, y0, x1, y1 = [int(round(v)) for v in r]
        except Exception:
            continue
        H, W = out.shape[:2]
        x0, x1 = sorted((max(0, min(x0, W)), max(0, min(x1, W))))
        y0, y1 = sorted((max(0, min(y0, H)), max(0, min(y1, H))))
        if x1 - x0 < 1 or y1 - y0 < 1:
            continue
        if mode == 'cut':
            if i > 0:
                break          # 切掉后行号整体上移，后面的框坐标不再有效
            out = np.delete(out, np.s_[y0:y1], axis=0)
            continue
        # fill：逐列在框的上下两行之间做线性过渡。白底页面就是填白，
        # 带底纹/渐变的页面也不会留下突兀的色块。
        top_row = out[y0 - 1, x0:x1].astype(np.float32) if y0 > 0 else None
        bot_row = out[y1, x0:x1].astype(np.float32) if y1 < H else None
        n = y1 - y0
        if bg is not None:
            out[y0:y1, x0:x1] = np.asarray(bg, np.uint8)[:3]
        elif top_row is not None and bot_row is not None:
            t = np.linspace(0.0, 1.0, n, dtype=np.float32).reshape(n, 1, 1)
            out[y0:y1, x0:x1] = (top_row[None] * (1.0 - t) + bot_row[None] * t).astype(np.uint8)
        elif top_row is not None:
            out[y0:y1, x0:x1] = np.repeat(top_row[None], n, axis=0).astype(np.uint8)
        elif bot_row is not None:
            out[y0:y1, x0:x1] = np.repeat(bot_row[None], n, axis=0).astype(np.uint8)
        else:
            out[y0:y1, x0:x1] = 255
    return out


def save_image(img, path, quality=92):
    ext = os.path.splitext(path)[1].lower()
    params = []
    if ext in ('.jpg', '.jpeg'):
        params = [int(cv2.IMWRITE_JPEG_QUALITY), int(quality)]
    ok, buf = cv2.imencode(ext if ext else '.png', img, params)
    if not ok:
        raise IOError('编码失败')
    with open(path, 'wb') as fh:
        fh.write(buf.tobytes())
    return path


def save_slices(img, path, max_height=20000, quality=92):
    h = img.shape[0]
    if h <= max_height:
        return [save_image(img, path, quality)]
    base, ext = os.path.splitext(path)
    out = []
    i = 0
    for y in range(0, h, max_height):
        i += 1
        out.append(save_image(img[y:y + max_height], '%s_%02d%s' % (base, i, ext), quality))
    return out


