# -*- coding: utf-8 -*-
"""主窗口"""

import os

from PySide6.QtCore import Qt, QThread, Signal, QTimer
from PySide6.QtGui import QFont, QAction, QIcon
from PySide6.QtWidgets import (QMainWindow, QWidget, QVBoxLayout, QHBoxLayout, QLabel,
                               QPushButton, QRadioButton, QButtonGroup, QComboBox,
                               QCheckBox, QProgressBar, QFileDialog, QScrollArea,
                               QGroupBox, QLineEdit, QMessageBox, QSizePolicy, QFrame)

from . import core
from .ui_preview import PreviewWidget, DropArea
from .ui_widgets import Stepper, TimelineSlider

MAX_SECONDS = 300.0          # 5 分钟；真正的闸门是 core 里的像素预算


def fmt_time(sec):
    sec = max(0.0, float(sec))
    return '%d:%05.2f' % (int(sec // 60), sec % 60)


class StitchWorker(QThread):
    progressed = Signal(int, str)
    finished_ok = Signal(dict)
    failed = Signal(str)

    def __init__(self, path, rect, in_sec, out_sec, axis, step, max_shift, conf_thr,
                 auto_band=True, auto_overlay=True, manual=None):
        super().__init__()
        self.args = (path, rect, in_sec, out_sec, axis, step, max_shift, conf_thr)
        self.auto_band = bool(auto_band)
        self.auto_overlay = bool(auto_overlay)
        self.manual = manual
        self._cancel = False

    def cancel(self):
        self._cancel = True

    def run(self):
        try:
            res = core.stitch(*self.args,
                              auto_band=self.auto_band,
                              auto_overlay=self.auto_overlay,
                              progress=lambda v, m: self.progressed.emit(int(v), m),
                              cancel=lambda: self._cancel,
                              manual=self.manual)
        except core.Cancelled:
            self.failed.emit('已取消')
        except Exception as exc:  # noqa: BLE001
            self.failed.emit('%s: %s' % (type(exc).__name__, exc))
        else:
            self.finished_ok.emit(res)


class MainWindow(QMainWindow):
    def __init__(self):
        super().__init__()
        self.setWindowTitle('视频转长图')
        self.resize(1024, 660)
        self.setMinimumSize(1024, 600)
        self.setAcceptDrops(True)

        self.video = None          # 视频信息 dict
        self.cap = None
        self._tmpdir = None
        self.worker = None
        self._gen = 0              # 每次开工 +1，旧线程迟到的信号一律丢弃
        self.result = None
        self.manual = {}
        self.result_win = None

        self._preview_timer = QTimer(self)
        self._preview_timer.setSingleShot(True)
        self._preview_timer.timeout.connect(self._render_preview)

        root = QWidget()
        self.setCentralWidget(root)
        lay = QHBoxLayout(root)
        lay.setContentsMargins(10, 10, 10, 10)
        lay.setSpacing(10)
        lay.addWidget(self._scroll(self._build_left(), 300), 0)
        lay.addWidget(self._build_center(), 1)
        lay.addWidget(self._build_right(), 0)
        self._status('拖入视频开始。支持 5 分钟以内、单一方向滚动或摇拍的画面。')

    def _scroll(self, w, width):
        """把竖栏包进滚动区：窗口高度较小（1024×660）时左栏内容不会被压扁"""
        sa = QScrollArea()
        sa.setWidget(w)
        sa.setWidgetResizable(True)
        sa.setFrameShape(QFrame.NoFrame)
        sa.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        sa.setVerticalScrollBarPolicy(Qt.ScrollBarAsNeeded)
        sa.setFixedWidth(width + 16)
        sa.setStyleSheet('QScrollArea{background:transparent;border:0;}')
        return sa

    # ------------------------------------------------------------ 左栏
    def _build_left(self):
        box = QWidget()
        box.setFixedWidth(300)
        v = QVBoxLayout(box)
        v.setContentsMargins(0, 0, 0, 0)
        v.setSpacing(6)

        v.addWidget(self._title('1  导入'))
        self.drop = DropArea()
        self.drop.fileDropped.connect(self.load_video)
        self.drop.clicked.connect(self._pick_file)
        v.addWidget(self.drop)

        self.lb_info = QLabel('未选择文件')
        self.lb_info.setWordWrap(True)
        self.lb_info.setStyleSheet(
            'background:#fff;border:1px solid #E1E4EA;border-radius:8px;padding:8px;color:#3C3F45;')
        self.lb_info.setMinimumHeight(74)
        v.addWidget(self.lb_info)

        v.addWidget(self._title('2  内容区'))
        row = QHBoxLayout()
        b_full = QPushButton('全屏')
        b_full.clicked.connect(lambda: self.preview.reset_selection())
        row.addWidget(b_full)
        row.addStretch(1)
        v.addLayout(row)

        self.chk_band = QCheckBox('自动去固定栏（推荐）')
        self.chk_band.setChecked(True)
        self.chk_band.setStyleSheet('font-size:12px;color:#3C3F45;')
        self.chk_band.toggled.connect(self._on_band_toggled)
        v.addWidget(self.chk_band)

        self.chk_overlay = QCheckBox('自动抹除悬浮元素（推荐）')
        self.chk_overlay.setChecked(True)
        self.chk_overlay.setStyleSheet('font-size:12px;color:#3C3F45;')
        self.chk_overlay.toggled.connect(self._on_overlay_toggled)
        v.addWidget(self.chk_overlay)

        lb = QLabel('默认整幅。可直接在预览里拖动方框，框外像素不参与拼接。')
        lb.setWordWrap(True)
        lb.setStyleSheet('color:#8A8F99;font-size:11px;')
        v.addWidget(lb)

        v.addWidget(self._title('3  方向'))
        self.rb_v = QRadioButton('纵向滚动 / 上下摇')
        self.rb_h = QRadioButton('横向滑动 / 左右摇')
        self.rb_a = QRadioButton('自动判断')
        # 默认自动判断：横卷摇拍（长画、宽表格）与竖版滚屏都会遇到，
        # 预先钉死纵向会把横版素材判错一整轮。
        self.rb_a.setChecked(True)
        self._dir_group = QButtonGroup(self)
        for rb in (self.rb_v, self.rb_h, self.rb_a):
            self._dir_group.addButton(rb)
            v.addWidget(rb)

        v.addWidget(self._title('4  高级参数'))
        adv = QGroupBox('显示高级参数')
        adv.setCheckable(True)
        adv.setChecked(True)
        av = QVBoxLayout(adv)
        av.setSpacing(4)
        self.sp_step = self._spin_row(av, '抽帧步长', 2, 30, 6)
        self.sp_shift = self._spin_row(av, '最大单帧位移', 100, 1200, 400)
        self.sp_conf = self._dspin_row(av, '置信度阈值', 0.3, 1.0, 0.55, 0.05)
        v.addWidget(adv)
        v.addStretch(1)

        ver = QHBoxLayout()
        ver.addStretch(1)
        v.addLayout(ver)
        return box

    def _spin_row(self, layout, name, lo, hi, val, step=1):
        row = QHBoxLayout()
        lb = QLabel(name)
        lb.setStyleSheet('font-size:12px;color:#3C3F45;')
        sp = Stepper(lo, hi, val, step, 0)
        row.addWidget(lb)
        row.addStretch(1)
        row.addWidget(sp)
        layout.addLayout(row)
        return sp

    def _dspin_row(self, layout, name, lo, hi, val, step):
        row = QHBoxLayout()
        lb = QLabel(name)
        lb.setStyleSheet('font-size:12px;color:#3C3F45;')
        sp = Stepper(lo, hi, val, step, 2)
        row.addWidget(lb)
        row.addStretch(1)
        row.addWidget(sp)
        layout.addLayout(row)
        return sp

    # ------------------------------------------------------------ 中栏
    def _build_center(self):
        box = QWidget()
        v = QVBoxLayout(box)
        v.setContentsMargins(0, 0, 0, 0)
        v.setSpacing(8)

        self.preview = PreviewWidget()
        self.preview.selectionChanged.connect(self._on_sel)
        v.addWidget(self.preview, 1)

        tl = QFrame()
        tl.setStyleSheet('background:#F7F8FA;border:1px solid #E1E4EA;border-radius:10px;')
        tv = QVBoxLayout(tl)
        tv.setContentsMargins(10, 8, 10, 8)
        tv.setSpacing(6)

        self.slider = TimelineSlider()
        self.slider.valueChanged.connect(self._on_slider_moved)
        tv.addWidget(self.slider)

        row1 = QHBoxLayout()
        row1.setSpacing(10)
        self.lb_in = QLabel('起点 —')
        self.lb_out = QLabel('终点 —')
        self.lb_span = QLabel('时长 —')
        for w in (self.lb_in, self.lb_out, self.lb_span):
            w.setStyleSheet('color:#3C3F45;font-size:11px;')
            row1.addWidget(w)
        row1.addStretch(1)
        tv.addLayout(row1)

        row = QHBoxLayout()
        row.setSpacing(6)
        for text, fn in (('◀ 上一帧', lambda: self._step(-1)),
                         ('下一帧 ▶', lambda: self._step(1)),
                         ('设头帧 (F)', self._set_in),
                         ('设尾帧 (L)', self._set_out)):
            b = QPushButton(text)
            b.setFixedHeight(26)
            b.setStyleSheet('QPushButton{padding:3px 6px;font-size:11px;}')
            b.clicked.connect(fn)
            row.addWidget(b)
        row.addStretch(1)
        tv.addLayout(row)
        v.addWidget(tl)

        self.lb_sel = QLabel('选区：整幅')
        self.lb_sel.setStyleSheet('color:#8A8F99;font-size:11px;')
        v.addWidget(self.lb_sel)
        return box

    # ------------------------------------------------------------ 右栏
    def _build_right(self):
        box = QWidget()
        box.setFixedWidth(250)
        v = QVBoxLayout(box)
        v.setContentsMargins(0, 0, 0, 0)
        v.setSpacing(8)

        v.addWidget(self._title('5  输出'))
        v.addWidget(self._small('格式'))
        self.cb_fmt = QComboBox()
        self.cb_fmt.addItems(['PNG', 'JPEG'])
        v.addWidget(self.cb_fmt)

        v.addWidget(self._small('输出目录'))
        row = QHBoxLayout()
        self.ed_out = QLineEdit()
        self.ed_out.setPlaceholderText('默认与视频同目录')
        b = QPushButton('…')
        b.setFixedWidth(32)
        b.clicked.connect(self._pick_dir)
        row.addWidget(self.ed_out)
        row.addWidget(b)
        v.addLayout(row)

        v.addStretch(1)
        self.btn_start = QPushButton('开始拼接')
        self.btn_start.setObjectName('primary')
        self.btn_start.setFixedHeight(46)
        self.btn_start.clicked.connect(self.start)
        v.addWidget(self.btn_start)

        self.btn_cancel = QPushButton('取消')
        self.btn_cancel.setVisible(False)
        self.btn_cancel.clicked.connect(self._cancel)
        v.addWidget(self.btn_cancel)

        self.prog = QProgressBar()
        self.prog.setRange(0, 100)
        self.prog.setValue(0)
        v.addWidget(self.prog)
        self.lb_status = self._small('待机')
        self.lb_status.setWordWrap(True)
        v.addWidget(self.lb_status)

        # 关于入口：右栏不滚动，放这儿一眼能找到（左栏是滚动区，放最下面会被挡住）
        self.btn_about = QPushButton('关于 · 检查升级')
        self.btn_about.setFlat(True)
        self.btn_about.setCursor(Qt.PointingHandCursor)
        self.btn_about.setStyleSheet(
            'QPushButton{color:#8A8F99;font-size:11px;border:0;background:transparent;}'
            'QPushButton:hover{color:#3F6BD6;}')
        self.btn_about.clicked.connect(self._about)
        v.addWidget(self.btn_about)
        return box

    def _title(self, text):
        lb = QLabel(text)
        f = lb.font()
        f.setPointSize(11)
        f.setBold(True)
        lb.setFont(f)
        lb.setStyleSheet('color:#262626;')
        return lb

    def _small(self, text):
        lb = QLabel(text)
        lb.setStyleSheet('color:#8A8F99;font-size:11px;')
        lb.setWordWrap(True)
        return lb

    # ------------------------------------------------------------ 导入
    def _pick_file(self):
        path, _ = QFileDialog.getOpenFileName(
            self, '选择视频', '', '视频文件 (*.mp4 *.mov *.mkv *.avi *.m4v);;所有文件 (*.*)')
        if path:
            self.load_video(path)

    def load_video(self, path):
        if not os.path.isfile(path):
            return
        try:
            info = core.probe(path)
        except Exception as exc:  # noqa: BLE001
            QMessageBox.warning(self, '打不开', str(exc))
            return
        if info['frames'] < 10:
            QMessageBox.warning(self, '视频太短', '帧数不足，无法拼接。')
            return
        self._release_cap()
        self.video = info
        self.manual = {}
        try:
            self.cap, self._tmpdir = core.open_capture(path)
        except Exception as exc:  # noqa: BLE001
            QMessageBox.warning(self, '打不开', str(exc))
            return

        self.lb_info.setText(
            '<b>%s</b><br>%d×%d · %.2f fps · %.1f 秒<br>%d 帧 · %.1f MB' % (
                os.path.basename(path), info['width'], info['height'], info['fps'],
                info['duration'], info['frames'], info['size_mb']))
        self.slider.setRange(0, info['frames'] - 1)
        self.slider.setValue(0)
        self.in_idx = 0
        self.out_idx = min(info['frames'] - 1, int(round(MAX_SECONDS * info['fps'])))
        self._sync_labels()
        if not self.ed_out.text():
            self.ed_out.setText(os.path.dirname(path))
        self._render_preview()
        if info['duration'] > MAX_SECONDS + 0.05:
            self._status('该视频 %.1f 秒，超过 5 分钟上限。请把终点设在起点后 5 分钟内，'
                         '否则无法开始。' % info['duration'])
        else:
            self._status('已载入。可直接点“开始拼接”，或先在预览里框选内容区。')

    def _release_cap(self):
        if self.cap is not None:
            self.cap.release()
            self.cap = None
        if self._tmpdir:
            import shutil
            shutil.rmtree(self._tmpdir, ignore_errors=True)
            self._tmpdir = None

    def _frame_idx(self):
        return self.slider.value()

    def _render_preview(self):
        if self.cap is None:
            return
        import cv2
        self.cap.set(cv2.CAP_PROP_POS_FRAMES, self._frame_idx())
        ok, frame = self.cap.read()
        if ok:
            self.preview.set_image(frame)
            self._on_sel(self.preview.selection())

    def _step(self, d):
        self.slider.setValue(max(0, min(self.slider.maximum(), self.slider.value() + d)))

    def _set_in(self):
        self.in_idx = self._frame_idx()
        if self.out_idx <= self.in_idx:
            self.out_idx = min(self.slider.maximum(),
                               self.in_idx + int(MAX_SECONDS * self.video['fps']))
        self._clamp_span()
        self._sync_labels()

    def _set_out(self):
        self.out_idx = self._frame_idx()
        if self.out_idx <= self.in_idx:
            self.out_idx = min(self.slider.maximum(), self.in_idx + 1)
        self._clamp_span()
        self._sync_labels()

    def _clamp_span(self):
        fps = self.video['fps']
        max_frames = int(round(MAX_SECONDS * fps))
        if self.out_idx - self.in_idx > max_frames:
            self.out_idx = self.in_idx + max_frames
            self._status('已自动把终点收到起点后 5 分钟（当前上限）。')

    def _sync_labels(self):
        if not self.video:
            return
        fps = self.video['fps']
        a = self.in_idx / fps
        b = self.out_idx / fps
        self.lb_in.setText('起点 %s' % fmt_time(a))
        self.lb_out.setText('终点 %s' % fmt_time(b))
        span = b - a
        self.lb_span.setText('时长 %.2f 秒%s' % (span, '（超上限）' if span > MAX_SECONDS + 0.02 else ''))
        self.slider.set_in_out(self.in_idx, self.out_idx)

    def _on_slider_moved(self, _v):
        self._on_sel(self.preview.selection())
        self._preview_timer.start(60)

    def _on_sel(self, rect):
        if not self.video:
            return
        x0, y0, x1, y1 = rect
        if self.preview.is_full():
            self.lb_sel.setText('选区：整幅 %d×%d（仍会自动剔除固定栏）' % (x1 - x0, y1 - y0))
        else:
            self.lb_sel.setText('选区：%d, %d → %d, %d（%d×%d）' % (x0, y0, x1, y1, x1 - x0, y1 - y0))

    def _auto_band_hint(self):
        self._status('固定栏与画面固定元素在拼接时自动识别，无需手动框。'
                     '若自动结果不理想，再手动框选。')

    def _on_band_toggled(self, on):
        if on:
            self._status('已开启自动去固定栏：拼接时识别顶部/底部固定条并整条剔除。')
        else:
            self._status('已关闭自动去固定栏：上下固定条会作为画面内容一起拼进去。')

    def _on_overlay_toggled(self, on):
        if on:
            self._status('已开启自动抹除悬浮元素：压在内容上的按钮、Banner、水印会被剔掉。')
        else:
            self._status('已关闭自动抹除悬浮元素：悬浮按钮等固定元素会留在长图里。'
                         '固定栏开关不受影响。')

    def _pick_dir(self):
        d = QFileDialog.getExistingDirectory(self, '输出目录', self.ed_out.text() or '.')
        if d:
            self.ed_out.setText(d)

    def _about(self):
        from .ui_about import AboutDialog
        AboutDialog(self).exec()

    # ------------------------------------------------------------ 执行
    def _axis(self):
        if self.rb_h.isChecked():
            return 'h'
        if self.rb_a.isChecked():
            return 'auto'
        return 'v'

    def _busy(self):
        return self.worker is not None and self.worker.isRunning()

    def _stop_worker(self, wait_ms=5000):
        """把正在跑的线程收掉，并让它的信号作废。

        连点"开始"、边跑边点重拼、跑到一半直接关窗，原来都会让两个线程
        同时往同一个结果窗里塞数据，或者 Qt 在线程还活着时销毁它。
        """
        w = self.worker
        self.worker = None
        self._gen += 1
        if w is None:
            return
        w.cancel()
        if not w.wait(wait_ms):
            w.terminate()          # 卡在解码/大图运算里时的最后手段
            w.wait(1500)

    def start(self):
        if not self.video:
            QMessageBox.information(self, '先选视频', '请先拖入一个视频文件。')
            return
        if self._busy():
            return
        fps = self.video['fps']
        if (self.out_idx - self.in_idx) / fps > MAX_SECONDS + 0.05:
            QMessageBox.warning(self, '超过 5 分钟', '当前版本只处理 5 分钟以内的片段，请先裁剪。')
            return
        rect = self.preview.selection()
        if rect[2] - rect[0] < 16 or rect[3] - rect[1] < 16:
            QMessageBox.warning(self, '选区太小', '请在预览里框出一个有效区域。')
            return
        self.manual = {}
        self._run(rect, self.in_idx / fps, self.out_idx / fps)

    def _run(self, rect, in_sec, out_sec):
        if self._busy():
            self._stop_worker()
        self._gen += 1
        gen = self._gen
        self.btn_start.setEnabled(False)
        self.btn_cancel.setVisible(True)
        self.btn_cancel.setEnabled(True)
        self.prog.setValue(0)
        self._status('处理中…')
        self.worker = StitchWorker(self.video['path'], rect, in_sec, out_sec,
                                   self._axis(), self.sp_step.value(),
                                   self.sp_shift.value(), self.sp_conf.value(),
                                   auto_band=self.chk_band.isChecked(),
                                   auto_overlay=self.chk_overlay.isChecked(),
                                   manual=dict(self.manual))
        self.worker.progressed.connect(lambda v, m, g=gen: self._on_progress(v, m, g))
        self.worker.finished_ok.connect(lambda r, g=gen: self._on_done(r, g))
        self.worker.failed.connect(lambda m, g=gen: self._on_fail(m, g))
        self.worker.start()

    def _cancel(self):
        w = self.worker
        if w is None:
            return
        w.cancel()
        self._status('正在取消…')
        self.btn_cancel.setEnabled(False)
        gen = self._gen

        def force():
            # 兜底：core 里的检查点已经密到秒级，但万一某一帧卡在解码或
            # 巨大 numpy 运算里出不来，也不能让按钮点了等于没点。
            if gen == self._gen and self.worker is w and w.isRunning():
                w.terminate()
                w.wait(1500)
                if gen == self._gen:
                    self._on_fail('已取消', gen)

        QTimer.singleShot(2500, force)

    def _on_progress(self, v, msg, gen=None):
        if gen is not None and gen != self._gen:
            return
        self.prog.setValue(v)
        if msg:
            self.lb_status.setText(msg)

    def _on_done(self, res, gen=None):
        if gen is not None and gen != self._gen:
            return                       # 上一轮迟到的结果，丢掉
        self.btn_start.setEnabled(True)
        self.btn_cancel.setVisible(False)
        self.prog.setValue(100)
        self.result = res
        rep = res['report']
        tip = '完成：%d×%d，用时 %.1f 秒' % (res['image'].shape[1], res['image'].shape[0], res['elapsed'])
        if rep['level'] != 'ok':
            tip += ' · 质量提示：' + '；'.join(rep['reasons'])
        self._status(tip)
        from .ui_result import ResultWindow
        if self.result_win is None:
            self.result_win = ResultWindow(res, self)
            self.result_win.restitchRequested.connect(self._restitch)
            self.result_win.finished.connect(self._on_result_closed)
        else:
            self.result_win.set_result(res, keep_manual=True)
        self.result_win.show()
        self.result_win.raise_()

    def _on_result_closed(self, *_):
        self.result_win = None

    def _on_fail(self, msg, gen=None):
        if gen is not None and gen != self._gen:
            return
        self.btn_start.setEnabled(True)
        self.btn_cancel.setVisible(False)
        self.prog.setValue(0)
        self._status('失败：' + msg)

    def _restitch(self, manual):
        if not self.result:
            return
        self.manual = dict(manual or {})
        self._run((0, 0, 0, 0) if False else self.preview.selection(),
                  self.in_idx / self.video['fps'], self.out_idx / self.video['fps'])

    # ------------------------------------------------------------ 杂项
    def _status(self, text):
        self.lb_status.setText(text)

    def dragEnterEvent(self, ev):
        if ev.mimeData().hasUrls():
            ev.acceptProposedAction()

    def dropEvent(self, ev):
        for url in ev.mimeData().urls():
            p = url.toLocalFile()
            if p and os.path.isfile(p):
                self.load_video(p)
                break

    def keyPressEvent(self, ev):
        k = ev.key()
        if k == Qt.Key_Left:
            self._step(-1)
        elif k == Qt.Key_Right:
            self._step(1)
        elif k == Qt.Key_F:
            self._set_in()
        elif k == Qt.Key_L:
            self._set_out()
        else:
            super().keyPressEvent(ev)

    def closeEvent(self, ev):
        if self._busy():
            self._status('正在停止后台任务…')
        self._stop_worker()
        self._release_cap()
        super().closeEvent(ev)
