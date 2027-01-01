# -*- coding: utf-8 -*-
"""结果窗口：分段预览、接缝检查、偏移微调、框选局部修正、导出"""

import os

import numpy as np
from PySide6.QtCore import Qt, Signal, QSize, QRect, QTimer
from PySide6.QtGui import QPixmap, QImage, QIcon, QPainter, QPen, QColor
from PySide6.QtWidgets import (QDialog, QLabel, QWidget, QVBoxLayout, QHBoxLayout, QSplitter,
                               QListWidget, QListWidgetItem, QScrollArea, QPushButton, QFrame,
                               QGroupBox, QFileDialog, QMessageBox, QComboBox)

from .ui_widgets import Stepper


def _to_pixmap(bgr):
    h, w = bgr.shape[:2]
    img = QImage(bgr.tobytes(), w, h, 3 * w, QImage.Format.Format_BGR888)
    return QPixmap.fromImage(img.copy())


class EraseCanvas(QLabel):
    """图片画布：按住左键拖一个框，用来标出要补救的那一块。

    框的坐标会换算回原图像素（rect_img），供 core.erase_rects 使用。
    """

    rectChanged = Signal(object)

    def __init__(self):
        super().__init__()
        self.setAlignment(Qt.AlignHCenter | Qt.AlignTop)
        self.setStyleSheet('background:#FAFBFC;')
        self.setCursor(Qt.CrossCursor)
        self._scale = 1.0
        self._sel = None          # 屏幕坐标 [x0,y0,x1,y1]
        self.rect_img = None      # 原图坐标 (x0,y0,x1,y1)

    def set_scale(self, s):
        self._scale = max(1e-6, float(s))

    def _origin(self):
        """图片在画布里的左上角偏移（像素）。

        画布撑满滚动视口、图片又按 AlignHCenter 居中时，鼠标坐标是相对
        画布的，而框选要的是相对图片的；不减掉这个偏移，长图越窄、
        两侧留白越宽，框选位置就偏得越离谱。
        """
        pm = self.pixmap()
        if pm is None or pm.isNull():
            return 0.0, 0.0
        ox = (self.width() - pm.width()) / 2.0 if self.alignment() & Qt.AlignHCenter else 0.0
        oy = (self.height() - pm.height()) / 2.0 if self.alignment() & Qt.AlignVCenter else 0.0
        return max(0.0, ox), max(0.0, oy)

    def clear_sel(self):
        self._sel = None
        self.rect_img = None
        self.update()
        self.rectChanged.emit(None)

    # ---------------------------------------------------------------- 事件
    def mousePressEvent(self, ev):
        if ev.button() == Qt.LeftButton:
            p = ev.position().toPoint()
            self._sel = [p.x(), p.y(), p.x(), p.y()]
            self.rect_img = None
            self.update()
        super().mousePressEvent(ev)

    def mouseMoveEvent(self, ev):
        if self._sel is not None and (ev.buttons() & Qt.LeftButton):
            p = ev.position().toPoint()
            self._sel[2], self._sel[3] = p.x(), p.y()
            self.update()
        super().mouseMoveEvent(ev)

    def mouseReleaseEvent(self, ev):
        if ev.button() == Qt.LeftButton and self._sel is not None:
            x0, y0, x1, y1 = self._sel
            x0, x1 = sorted((x0, x1))
            y0, y1 = sorted((y0, y1))
            if x1 - x0 < 6 or y1 - y0 < 6:
                self.clear_sel()
            else:
                s = self._scale
                ox, oy = self._origin()
                x0i = max(0, int(round((x0 - ox) / s)))
                y0i = max(0, int(round((y0 - oy) / s)))
                x1i = max(x0i + 1, int(round((x1 - ox) / s)))
                y1i = max(y0i + 1, int(round((y1 - oy) / s)))
                pm = self.pixmap()
                if pm is not None and not pm.isNull():     # 别越出图片
                    x1i = min(x1i, max(x0i + 1, int(round(pm.width() / s))))
                    y1i = min(y1i, max(y0i + 1, int(round(pm.height() / s))))
                self.rect_img = (x0i, y0i, x1i, y1i)
                self.rectChanged.emit(self.rect_img)
                self.update()
        super().mouseReleaseEvent(ev)

    def keyPressEvent(self, ev):
        if ev.key() == Qt.Key_Escape:
            self.clear_sel()
            return
        super().keyPressEvent(ev)

    # ---------------------------------------------------------------- 绘制
    def paintEvent(self, ev):
        super().paintEvent(ev)
        if not self._sel:
            return
        x0, y0, x1, y1 = [int(v) for v in self._sel]
        x0, x1 = sorted((x0, x1))
        y0, y1 = sorted((y0, y1))
        r = QRect(x0, y0, max(1, x1 - x0), max(1, y1 - y0))
        p = QPainter(self)
        p.fillRect(r, QColor(226, 59, 46, 42))
        p.setPen(QPen(QColor('#E23B2E'), 2, Qt.DashLine))
        p.drawRect(r)
        p.end()


class ResultWindow(QDialog):
    restitchRequested = Signal(dict)
    finished_ = Signal()

    def __init__(self, res, main):
        super().__init__(main)
        self.setWindowTitle('拼接结果 · 视频转长图')
        self.resize(1024, 660)
        self.setMinimumSize(860, 580)
        self.setModal(False)
        self.main = main
        self.res = res
        self.manual = {}
        self._segments = []
        self._undo = None           # 上一张图，供"撤销修正"用

        v = QVBoxLayout(self)
        v.setContentsMargins(10, 10, 10, 10)
        v.setSpacing(8)

        self.lb_head = QLabel()
        self.lb_head.setStyleSheet('font-size:13px;color:#262626;')
        v.addWidget(self.lb_head)

        sp = QSplitter(Qt.Horizontal)
        v.addWidget(sp, 1)

        # 左：分段
        left = QWidget()
        lv = QVBoxLayout(left)
        lv.setContentsMargins(0, 0, 0, 0)
        lv.addWidget(QLabel('分段'))
        self.lst = QListWidget()
        self.lst.setIconSize(QSize(96, 72))
        self.lst.currentRowChanged.connect(self._jump)
        lv.addWidget(self.lst, 1)
        left.setFixedWidth(160)
        sp.addWidget(left)

        # 中：长图（可框选）+ 缩放条
        mid = QWidget()
        mv = QVBoxLayout(mid)
        mv.setContentsMargins(0, 0, 0, 0)
        mv.setSpacing(4)
        self.scroll = QScrollArea()
        self.scroll.setWidgetResizable(True)
        self.canvas = EraseCanvas()
        self.canvas.rectChanged.connect(self._on_rect)
        self.scroll.setWidget(self.canvas)
        mv.addWidget(self.scroll, 1)

        zrow = QHBoxLayout()
        zrow.setSpacing(6)
        self.btn_zoom_out = QPushButton('缩小')
        self.btn_zoom_out.setFixedWidth(56)
        self.btn_zoom_out.clicked.connect(lambda: self._zoom_step(1 / 1.25))
        self.lb_zoom = QLabel('100%')
        self.lb_zoom.setFixedWidth(52)
        self.lb_zoom.setAlignment(Qt.AlignCenter)
        self.lb_zoom.setStyleSheet('color:#3C3F45;')
        self.btn_zoom_in = QPushButton('放大')
        self.btn_zoom_in.setFixedWidth(56)
        self.btn_zoom_in.clicked.connect(lambda: self._zoom_step(1.25))
        self.btn_zoom_fit = QPushButton('适应窗口')
        self.btn_zoom_fit.clicked.connect(self._fit_window)
        for wdg in (self.btn_zoom_out, self.lb_zoom, self.btn_zoom_in):
            zrow.addWidget(wdg)
        zrow.addWidget(self.btn_zoom_fit)
        zrow.addStretch(1)
        mv.addLayout(zrow)
        sp.addWidget(mid)

        # 右：检查与微调
        right = QWidget()
        rv = QVBoxLayout(right)
        rv.setContentsMargins(0, 0, 0, 0)
        rv.setSpacing(6)
        rv.addWidget(QLabel('接缝检查'))
        self.lst_issue = QListWidget()
        rv.addWidget(self.lst_issue, 1)

        gb = QGroupBox('偏移微调')
        gv = QVBoxLayout(gb)
        gv.setSpacing(4)
        row = QHBoxLayout()
        row.addWidget(QLabel('帧号'))
        self.sp_frame = Stepper(0, 0, 0, 1, 0)
        row.addWidget(self.sp_frame, 1)
        gv.addLayout(row)
        self.lb_frame_max = QLabel('/ 0')
        self.lb_frame_max.setStyleSheet('color:#8A8F99;font-size:11px;')
        gv.addWidget(self.lb_frame_max)

        row2 = QHBoxLayout()
        row2.addWidget(QLabel('偏移'))
        self.sp_delta = Stepper(-80, 80, 0, 1, 0, signed=True)
        row2.addWidget(self.sp_delta, 1)
        gv.addLayout(row2)
        self.lb_delta = QLabel('0 px（正数＝画面再往下走）')
        self.lb_delta.setStyleSheet('color:#8A8F99;font-size:11px;')
        self.lb_delta.setWordWrap(True)
        gv.addWidget(self.lb_delta)
        self.sp_delta.valueChanged.connect(
            lambda x: self.lb_delta.setText('%+d px' % int(x)))
        b = QPushButton('应用并重拼')
        b.clicked.connect(self._apply)
        gv.addWidget(b)
        rv.addWidget(gb)

        gb3 = QGroupBox('局部修正')
        g3 = QVBoxLayout(gb3)
        g3.setSpacing(4)
        tip = QLabel('在长图上拖框选中拼错的一块，再选下面一种处理。')
        tip.setWordWrap(True)
        tip.setStyleSheet('color:#8A8F99;font-size:11px;')
        g3.addWidget(tip)
        self.lb_rect = QLabel('未框选')
        self.lb_rect.setStyleSheet('color:#3C3F45;font-size:11px;')
        g3.addWidget(self.lb_rect)
        self.btn_fill = QPushButton('抹除框内（填邻近底色）')
        self.btn_fill.setEnabled(False)
        self.btn_fill.clicked.connect(lambda: self._erase('fill'))
        g3.addWidget(self.btn_fill)
        self.btn_cut = QPushButton('剪切整段（框须近整宽）')
        self.btn_cut.setEnabled(False)
        self.btn_cut.clicked.connect(lambda: self._erase('cut'))
        g3.addWidget(self.btn_cut)
        self.btn_undo = QPushButton('撤销修正')
        self.btn_undo.setEnabled(False)
        self.btn_undo.clicked.connect(self._undo_erase)
        g3.addWidget(self.btn_undo)
        rv.addWidget(gb3)

        self.cb_fmt = QComboBox()
        self.cb_fmt.addItems(['PNG', 'JPEG'])
        self.btn_png = QPushButton('导出图片')
        self.btn_png.clicked.connect(self._export)
        right.setFixedWidth(240)
        rsa = QScrollArea()
        rsa.setWidget(right)
        rsa.setWidgetResizable(True)
        rsa.setFrameShape(QFrame.NoFrame)
        rsa.setHorizontalScrollBarPolicy(Qt.ScrollBarAlwaysOff)
        rsa.setVerticalScrollBarPolicy(Qt.ScrollBarAsNeeded)
        rsa.setFixedWidth(252)
        rsa.setStyleSheet('QScrollArea{background:transparent;border:0;}')
        sp.addWidget(rsa)
        sp.setSizes([160, 602, 252])

        # 导出条常驻底部：1024×660 下右侧栏需要滚动，导出按钮不能跟着被卷走
        bot = QHBoxLayout()
        bot.setSpacing(8)
        bot.addWidget(QLabel('导出格式'))
        self.cb_fmt.setFixedWidth(90)
        bot.addWidget(self.cb_fmt)
        self.btn_png.setFixedHeight(34)
        bot.addWidget(self.btn_png)
        bot.addStretch(1)
        v.addLayout(bot)

        self.set_result(res)

    # ------------------------------------------------------------ 展示
    def set_result(self, res, keep_manual=False):
        self.res = res
        self._undo = None
        self.btn_undo.setEnabled(False)
        # 重拼回来时不清手动偏移：否则用户改一帧、重拼一次，前面积累的
        # 手动修正就被悄悄丢掉了，界面上还以为仍然生效。
        if not keep_manual:
            self.manual.clear()
        self.sp_delta.setValue(0)
        self.lb_delta.setText('0 px（正数＝画面再往下走）')
        rep = res['report']
        badge = {'ok': '通过', 'warn': '有风险提示'}.get(rep['level'], rep['level'])
        color = '#3C7D4A' if rep['level'] == 'ok' else '#C0392B'
        extra = ' · 已剔除画面固定元素' if rep.get('overlay_masked') else ''
        h, w = res['image'].shape[:2]
        self.lb_head.setText(
            '%d × %d · 用时 %.1f 秒 · <span style="color:%s">质量：%s</span>%s'
            % (w, h, res['elapsed'], color, badge, extra))

        self._show_image(res['image'])

        # 问题清单
        self.lst_issue.clear()

        def _item(text, tip):
            it = QListWidgetItem(text)
            it.setToolTip(tip)
            self.lst_issue.addItem(it)

        if rep['reasons']:
            for r in rep['reasons']:
                _item('⚠ ' + (r if len(r) <= 15 else r[:15] + '…'), r)
        else:
            _item('✓ 未发现倾角、速度、置信度异常', '')
        for kind, frame, msg in rep['issues'][:120]:
            short = msg if len(msg) <= 15 else msg[:15] + '…'
            _item('  帧 %d：%s' % (frame, short), msg)

        # 微调帧范围
        idxs = res.get('indexes') or []
        if len(idxs) > 1:
            self._frame_list = idxs[1:]
            n = len(self._frame_list) - 1
            self.sp_frame.setRange(0, n)
            self.sp_frame.setValue(0)
            self.lb_frame_max.setText('/ %d' % n)
        else:
            self._frame_list = []
            self.sp_frame.setRange(0, 0)
            self.lb_frame_max.setText('/ 0')

    def _show_image(self, img):
        """只刷新图与分段（局部修正后调用，不动问题清单与帧号）"""
        h, w = img.shape[:2]
        self.canvas.clear_sel()
        self.lb_rect.setText('未框选')
        self._pix = _to_pixmap(img)
        self._img_hw = (h, w)
        self._h, self._w = h, w

        # 分段：竖版按行切、横版按列切。
        # 原来一律按行切，横版长图（宽远大于高）就切出一堆横向长条，
        # 左栏看起来像"竖向分段"，其实是把横图横着剁了。
        self.lst.clear()
        self._segments = []
        vertical = w <= h * 1.15
        self._seg_axis = 'v' if vertical else 'h'
        if vertical:
            span = max(600, int(h / 8)) if h > 600 else h
            total = h
        else:
            span = max(600, int(w / 8)) if w > 600 else w
            total = w
        self._seg_starts = []
        pos = 0
        idx = 0
        while pos < total:
            idx += 1
            end = min(total, pos + span)
            part = img[pos:end] if vertical else img[:, pos:end]
            icon = QIcon(_to_pixmap(part).scaled(96, 72, Qt.KeepAspectRatio,
                                                 Qt.SmoothTransformation))
            item = QListWidgetItem(icon, '段 %d' % idx)
            item.setSizeHint(QSize(108, 80))
            self.lst.addItem(item)
            self._seg_starts.append(pos)
            pos += span

        self._fit_mode = True
        self._fit_window()

    # ------------------------------------------------------------ 缩放
    def _scale_cap(self):
        """缩放上限：像素总数别太大，否则一张 QPixmap 就能吃掉几百 MB"""
        h, w = getattr(self, '_img_hw', (1, 1))
        px = float(w) * float(h)
        if px <= 0:
            return 1.0
        return max(0.05, min(4.0, (2.4e7 / px) ** 0.5))

    def _set_zoom(self, s):
        if not hasattr(self, '_pix'):
            return
        h, w = self._img_hw
        s = max(0.05, min(float(s), self._scale_cap()))
        self._zoom = s
        if abs(s - 1.0) < 1e-3:
            pm = self._pix
        else:
            pm = self._pix.scaled(max(1, int(w * s)), max(1, int(h * s)),
                                  Qt.IgnoreAspectRatio, Qt.SmoothTransformation)
        self.canvas.setPixmap(pm)
        self.canvas.resize(pm.size())
        self.canvas.set_scale(s)
        self.lb_zoom.setText('%d%%' % int(round(s * 100)))

    def _fit_window(self):
        """自适应：竖版铺满预览宽度、横版铺满预览高度"""
        if not hasattr(self, '_pix'):
            return
        h, w = self._img_hw
        vw = max(120, self.scroll.viewport().width() - 26)
        vh = max(80, self.scroll.viewport().height() - 26)
        if w > h:
            s = vh / float(h)          # 横版：高度铺满，横向滚动看全貌
        else:
            s = vw / float(w)          # 竖版：宽度铺满
        self._fit_mode = True
        s = min(s, self._scale_cap())
        if abs(s - getattr(self, '_zoom', -1.0)) < 0.005:
            return                     # 没变就别重画，避免和滚动条互相触发
        self._set_zoom(s)

    def _fit_later(self):
        """布局还没落定时（窗口刚 show、分栏刚分好）视口宽度是错的，
        延迟一拍再量，否则自适应会算出一个偏小的比例。"""
        if getattr(self, '_fit_mode', False):
            QTimer.singleShot(0, self._fit_window)

    def _zoom_step(self, f):
        self._fit_mode = False
        self._set_zoom(getattr(self, '_zoom', 1.0) * f)

    def resizeEvent(self, ev):
        super().resizeEvent(ev)
        self._fit_later()

    def showEvent(self, ev):
        super().showEvent(ev)
        self._fit_later()

    def _jump(self, row):
        if row < 0 or not getattr(self, '_seg_starts', None) or row >= len(self._seg_starts):
            return
        s = getattr(self, '_zoom', 1.0)
        pos = int(self._seg_starts[row] * s)
        if getattr(self, '_seg_axis', 'v') == 'v':
            self.scroll.verticalScrollBar().setValue(pos)
        else:
            self.scroll.horizontalScrollBar().setValue(pos)

    # ------------------------------------------------------------ 局部修正
    def _on_rect(self, rect):
        self._rect = rect
        has = rect is not None
        self.btn_fill.setEnabled(has)
        self.btn_cut.setEnabled(has)
        if has:
            x0, y0, x1, y1 = rect
            self.lb_rect.setText('框选 x %d~%d, y %d~%d（%d×%d）'
                                 % (x0, x1, y0, y1, x1 - x0, y1 - y0))
        else:
            self.lb_rect.setText('未框选')

    def _erase(self, mode):
        rect = getattr(self, '_rect', None)
        if not rect:
            return
        from . import core
        img = self.res['image']
        h, w = img.shape[:2]
        x0, y0, x1, y1 = rect
        if mode == 'cut':
            if x0 > w * 0.05 or x1 < w * 0.95:
                QMessageBox.information(self, '剪切整段',
                                        '这条要框到左右两边（或点「抹除框内」只处理这一小块）。')
                return
            if y1 - y0 < 20:
                QMessageBox.information(self, '剪切整段', '框选的行数太少，至少 20 行。')
                return
        self._undo = img.copy()
        self.btn_undo.setEnabled(True)
        self.res['image'] = core.erase_rects(img, [rect], mode=mode)
        self._show_image(self.res['image'])
        self._sync_size_label()

    def _sync_size_label(self):
        import re
        h, w = self.res['image'].shape[:2]
        self.lb_head.setText(re.sub(r'^\d+ × \d+', '%d × %d' % (w, h), self.lb_head.text()))

    def _undo_erase(self):
        if self._undo is None:
            return
        self.res['image'] = self._undo
        self._undo = None
        self.btn_undo.setEnabled(False)
        self._show_image(self.res['image'])
        self._sync_size_label()

    def _apply(self):
        if not self._frame_list:
            return
        pos = self.sp_frame.value()
        if pos < 0 or pos >= len(self._frame_list):
            return
        frame = self._frame_list[pos]
        d = int(self.sp_delta.value())
        if d:
            self.manual[frame] = d
        else:
            self.manual.pop(frame, None)      # 归零就是"取消这一帧的修正"
        self.restitchRequested.emit(dict(self.manual))

    # ------------------------------------------------------------ 导出
    def _export(self):
        img = self.res['image']
        fmt = self.cb_fmt.currentText()
        ext = '.png' if fmt == 'PNG' else '.jpg'
        out_dir = self.main.ed_out.text().strip() or os.path.dirname(
            self.main.video['path'] if self.main.video else '.')
        default = os.path.join(out_dir, '长图' + ext)
        path, _ = QFileDialog.getSaveFileName(self, '导出', default,
                                              'PNG 图片 (*.png);;JPEG 图片 (*.jpg)')
        if not path:
            return
        if not path.lower().endswith(('.png', '.jpg', '.jpeg')):
            path += ext
        try:
            from . import core
            # 单图最长边由程序自己卡（core.MAX_CANVAS_H），界面不再让用户调切片高度；
            # 只有在特别长、超过导出上限时才自动分片，并明确告知。
            if img.shape[0] > core.MAX_CANVAS_H:
                files = core.save_slices(img, path, max_height=core.MAX_CANVAS_H)
                QMessageBox.information(self, '导出完成',
                                        '单图超过 %d 行，已自动切成 %d 张：\n%s'
                                        % (core.MAX_CANVAS_H, len(files), '\n'.join(files)))
            else:
                core.save_image(img, path)
                QMessageBox.information(self, '导出完成', path)
        except Exception as exc:  # noqa: BLE001
            QMessageBox.warning(self, '导出失败', str(exc))

    def closeEvent(self, ev):
        self.finished_.emit()
        super().closeEvent(ev)
