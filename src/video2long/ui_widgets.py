# -*- coding: utf-8 -*-
"""自绘小控件：数值步进器 + 时间轴

为什么要自己画：
1. QSpinBox 的上下两个小箭头在浅色主题 + 全局 QSS 下经常被压成看不见的小灰块，
   而且方向是"上增下减"，和用户习惯的"左减右加"不一致；
2. 原生 QSlider 的 sub-page 只能从最左端填到当前值，头帧之前也会被涂成蓝色，
   做不到"只有头帧到尾帧之间是蓝色"。
"""

from PySide6.QtCore import Qt, QRectF, Signal, QPointF
from PySide6.QtGui import QPainter, QColor, QPen, QBrush, QFont
from PySide6.QtWidgets import QWidget, QHBoxLayout, QLabel, QPushButton, QSizePolicy

BTN_QSS = ('QPushButton{background:#F2F4F8;border:1px solid #D8DDE5;border-radius:6px;'
           'padding:0px;margin:0px;}'
           'QPushButton:hover{background:#E8ECF4;}'
           'QPushButton:pressed{background:#DCE3EF;}')


class StepButton(QPushButton):
    """只画一根横线（减）或横竖两线（加）的方按钮。

    图形用 QPainter 直接画，不依赖字体里有没有 '−' 这个字形，
    所以不会被 QSS 的 padding 挤掉、也不会在缺字形的系统上显示成方框。
    """

    def __init__(self, plus=False, parent=None):
        super().__init__(parent)
        self._plus = plus
        self.setFixedSize(24, 24)
        self.setCursor(Qt.PointingHandCursor)
        self.setStyleSheet(BTN_QSS)
        self.setFocusPolicy(Qt.NoFocus)

    def paintEvent(self, ev):
        super().paintEvent(ev)
        p = QPainter(self)
        p.setRenderHint(QPainter.Antialiasing, True)
        p.setPen(QPen(QColor('#2F3540'), 2.0, Qt.SolidLine, Qt.RoundCap))
        c = QPointF(self.width() / 2.0, self.height() / 2.0)
        half = 5.0
        p.drawLine(QPointF(c.x() - half, c.y()), QPointF(c.x() + half, c.y()))
        if self._plus:
            p.drawLine(QPointF(c.x(), c.y() - half), QPointF(c.x(), c.y() + half))
        p.end()


class Stepper(QWidget):
    """左「−」——数值——右「+」"""

    valueChanged = Signal(float)

    def __init__(self, lo=0, hi=100, val=0, step=1, decimals=0, signed=False, parent=None):
        super().__init__(parent)
        self._lo, self._hi = lo, hi
        self._step = step
        self._dec = decimals
        self._signed = signed
        self._val = float(val)

        lay = QHBoxLayout(self)
        lay.setContentsMargins(0, 0, 0, 0)
        lay.setSpacing(4)
        self.b_minus = StepButton(False)
        self.b_plus = StepButton(True)
        self.lb = QLabel(self._text())
        self.lb.setAlignment(Qt.AlignCenter)
        self.lb.setMinimumWidth(48)
        self.lb.setStyleSheet('font-size:13px;color:#22262E;font-weight:600;')
        lay.addWidget(self.b_minus)
        lay.addWidget(self.lb, 1)
        lay.addWidget(self.b_plus)
        self.setSizePolicy(QSizePolicy.Fixed, QSizePolicy.Fixed)
        self.setFixedHeight(24)

        self.b_minus.clicked.connect(lambda: self._bump(-1))
        self.b_plus.clicked.connect(lambda: self._bump(1))

    # ---------------------------------------------------------------- 数据
    def _text(self):
        if self._dec <= 0:
            fmt = '%+d' if self._signed else '%d'
            return fmt % int(round(self._val))
        fmt = '%+.*f' if self._signed else '%.*f'
        return fmt % (self._dec, self._val)

    def _emit(self):
        self.lb.setText(self._text())
        self.valueChanged.emit(self.value())

    def _bump(self, d):
        self.setValue(self._val + d * self._step)

    def setRange(self, lo, hi):
        self._lo, self._hi = lo, hi
        self.setValue(self._val)

    def setSingleStep(self, s):
        self._step = s

    def setDecimals(self, n):
        self._dec = n
        self._emit()

    def setValue(self, v):
        v = min(max(float(v), self._lo), self._hi)
        if self._dec <= 0:
            v = float(int(round(v)))
        else:
            v = round(v, self._dec)
        if abs(v - self._val) < 1e-9:
            self.lb.setText(self._text())
            return
        self._val = v
        self._emit()

    def value(self):
        return int(round(self._val)) if self._dec <= 0 else float(self._val)

    def setEnabled(self, on):  # noqa: N802
        super().setEnabled(on)
        self.b_minus.setEnabled(on)
        self.b_plus.setEnabled(on)

    # 滚轮也能调
    def wheelEvent(self, ev):
        dy = ev.angleDelta().y() or ev.pixelDelta().y()
        if not dy:                  # 只有横向分量（触摸板横扫）：不吞事件
            ev.ignore()
            return
        self._bump(1 if dy > 0 else -1)
        ev.accept()


class TimelineSlider(QWidget):
    """视频时间轴：只有 [in_idx, out_idx] 之间是蓝色，其余为白底。"""

    valueChanged = Signal(float)

    def __init__(self, parent=None):
        super().__init__(parent)
        self._lo, self._hi = 0, 0
        self._val = 0
        self._in, self._out = 0, 0
        self._drag = False
        self.setMinimumHeight(22)
        self.setMaximumHeight(22)
        self.setSizePolicy(QSizePolicy.Expanding, QSizePolicy.Fixed)
        self.setCursor(Qt.PointingHandCursor)
        self.setMouseTracking(True)

    # ---------------------------------------------------------------- 数据
    def setRange(self, lo, hi):
        self._lo, self._hi = int(lo), max(int(lo) + 1, int(hi))
        self._val = min(max(self._val, self._lo), self._hi)
        self.update()

    def set_in_out(self, a, b):
        self._in, self._out = int(a), int(b)
        self.update()

    def value(self):
        return self._val

    def maximum(self):
        return self._hi

    def minimum(self):
        return self._lo

    def setValue(self, v):
        v = int(max(self._lo, min(self._hi, int(v))))
        if v == self._val:
            self.update()
            return
        self._val = v
        self.update()
        self.valueChanged.emit(float(v))

    # ---------------------------------------------------------------- 交互
    def _x_of(self, v):
        pad = 6.0
        span = max(1, self._hi - self._lo)
        return pad + (self.width() - 2 * pad) * (v - self._lo) / float(span)

    def _v_of(self, x):
        pad = 6.0
        span = max(1, self._hi - self._lo)
        f = (x - pad) / max(1.0, self.width() - 2 * pad)
        return int(round(self._lo + max(0.0, min(1.0, f)) * span))

    def mousePressEvent(self, ev):
        if ev.button() == Qt.LeftButton:
            self._drag = True
            self.setValue(self._v_of(ev.position().x()))

    def mouseMoveEvent(self, ev):
        if self._drag:
            self.setValue(self._v_of(ev.position().x()))

    def mouseReleaseEvent(self, ev):
        self._drag = False

    # ---------------------------------------------------------------- 绘制
    def paintEvent(self, ev):
        p = QPainter(self)
        p.setRenderHint(QPainter.Antialiasing, True)
        w, h = self.width(), self.height()
        cy = h / 2.0
        bar_h = 6.0
        pad = 6.0

        track = QRectF(pad, cy - bar_h / 2, max(1.0, w - 2 * pad), bar_h)
        # 轨道：白底
        p.setPen(QPen(QColor('#D5DAE3'), 1.0))
        p.setBrush(QBrush(QColor('#FFFFFF')))
        p.drawRoundedRect(track, bar_h / 2, bar_h / 2)

        # 仅头尾帧之间填蓝
        if self._hi > self._lo and self._out > self._in:
            x1 = self._x_of(self._in)
            x2 = self._x_of(self._out)
            seg = QRectF(x1, cy - bar_h / 2, max(1.0, x2 - x1), bar_h)
            p.setPen(Qt.NoPen)
            p.setBrush(QBrush(QColor('#2F6FED')))
            p.drawRoundedRect(seg, bar_h / 2, bar_h / 2)

        # 头尾帧刻度
        if self._hi > self._lo:
            p.setPen(QPen(QColor('#2F6FED'), 1.5))
            for idx in (self._in, self._out):
                x = self._x_of(idx)
                p.drawLine(QPointF(x, cy - 7), QPointF(x, cy + 7))

        # 当前位置手柄
        x = self._x_of(self._val)
        p.setPen(QPen(QColor('#2F6FED'), 2.0))
        p.setBrush(QBrush(QColor('#FFFFFF')))
        p.drawEllipse(QPointF(x, cy), 6.0, 6.0)
        p.end()
