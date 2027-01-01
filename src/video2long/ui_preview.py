# -*- coding: utf-8 -*-
"""预览与框选控件、拖拽导入区"""

from PySide6.QtCore import Qt, QRectF, QPointF, Signal
from PySide6.QtGui import QPainter, QPen, QColor, QPixmap, QImage, QFont
from PySide6.QtWidgets import QWidget, QFrame, QSizePolicy

ACC = QColor('#C0392B')
BLUE = QColor('#2F6FED')
DIM = QColor(0, 0, 0, 110)


class PreviewWidget(QWidget):
    """显示视频帧，红色选框可拖动/缩放，默认整幅"""

    selectionChanged = Signal(tuple)

    HIT = 10  # 命中半径

    def __init__(self, parent=None):
        super().__init__(parent)
        self.setMinimumSize(360, 260)
        self.setMouseTracking(True)
        self.setSizePolicy(QSizePolicy.Expanding, QSizePolicy.Expanding)
        self.setStyleSheet('background:#2B2B2B;')
        self._pix = None
        self._iw = 0
        self._ih = 0
        self.sel = QRectF()
        self._mode = None
        self._anchor = QPointF()
        self._sel0 = QRectF()

    # ---------- 数据 ----------
    def set_image(self, bgr):
        h, w = bgr.shape[:2]
        img = QImage(bgr.tobytes(), w, h, 3 * w, QImage.Format.Format_BGR888)
        self._pix = QPixmap.fromImage(img.copy())
        first = (self._iw == 0)
        same_size = (self._iw == w and self._ih == h)
        self._iw, self._ih = w, h
        # 只在第一次载入（或换了个尺寸不同的视频）时重置为整幅；
        # 同一视频里拖时间轴换帧，用户已经拖好的选框必须保留。
        if first or not same_size:
            self.sel = QRectF(0, 0, w, h)
        else:
            self.sel = self.sel.intersected(QRectF(0, 0, w, h))
            if self.sel.width() < 16 or self.sel.height() < 16:
                self.sel = QRectF(0, 0, w, h)
        self.update()

    def has_image(self):
        return self._pix is not None

    def full_rect(self):
        return (0, 0, self._iw, self._ih)

    def selection(self):
        if self._iw == 0:
            return (0, 0, 0, 0)
        r = self.sel.normalized()
        x0 = max(0, min(self._iw - 2, int(round(r.left()))))
        y0 = max(0, min(self._ih - 2, int(round(r.top()))))
        x1 = max(x0 + 2, min(self._iw, int(round(r.right()))))
        y1 = max(y0 + 2, min(self._ih, int(round(r.bottom()))))
        return (x0, y0, x1, y1)

    def is_full(self):
        x0, y0, x1, y1 = self.selection()
        return x0 <= 1 and y0 <= 1 and x1 >= self._iw - 1 and y1 >= self._ih - 1

    def reset_selection(self):
        if self._iw:
            self.sel = QRectF(0, 0, self._iw, self._ih)
            self.update()
            self.selectionChanged.emit(self.selection())

    def set_selection(self, x0, y0, x1, y1):
        if not self._iw:
            return
        self.sel = QRectF(x0, y0, x1 - x0, y1 - y0)
        self.update()
        self.selectionChanged.emit(self.selection())

    # ---------- 坐标映射 ----------
    def _view(self):
        if not self._iw:
            return QRectF()
        s = min(self.width() / self._iw, self.height() / self._ih)
        dw, dh = self._iw * s, self._ih * s
        return QRectF((self.width() - dw) / 2, (self.height() - dh) / 2, dw, dh)

    def _to_img(self, pt):
        v = self._view()
        if v.width() == 0:
            return QPointF(0, 0)
        s = v.width() / self._iw
        return QPointF((pt.x() - v.left()) / s, (pt.y() - v.top()) / s)

    def _to_widget(self, r):
        v = self._view()
        if not self._iw:
            return QRectF()
        s = v.width() / self._iw
        return QRectF(v.left() + r.left() * s, v.top() + r.top() * s, r.width() * s, r.height() * s)

    def _handles(self, wr):
        x0, y0, x1, y1 = wr.left(), wr.top(), wr.right(), wr.bottom()
        mx, my = (x0 + x1) / 2, (y0 + y1) / 2
        return {
            'tl': QPointF(x0, y0), 't': QPointF(mx, y0), 'tr': QPointF(x1, y0),
            'l': QPointF(x0, my), 'r': QPointF(x1, my),
            'bl': QPointF(x0, y1), 'b': QPointF(mx, y1), 'br': QPointF(x1, y1),
        }

    def _hit(self, pos):
        if not self._pix:
            return None
        wr = self._to_widget(self.sel.normalized())
        for name, pt in self._handles(wr).items():
            if abs(pos.x() - pt.x()) <= self.HIT and abs(pos.y() - pt.y()) <= self.HIT:
                return name
        if wr.contains(pos):
            return 'move'
        return None

    # ---------- 绘制 ----------
    def paintEvent(self, ev):
        p = QPainter(self)
        p.setRenderHint(QPainter.SmoothPixmapTransform, True)
        p.fillRect(self.rect(), QColor('#2B2B2B'))
        if not self._pix:
            p.setPen(QColor('#9AA0AA'))
            f = p.font()
            f.setPointSize(10)
            p.setFont(f)
            txt = ('视频拖入后可调整红色选框以确定拼图截取的有效区域\n'
                   '视频滚动或摇拍方向必须严格保持垂直或水平，超出90°及180°倾角±2°的，'
                   '将无法完成长图拼接')
            p.drawText(self.rect().adjusted(28, 20, -28, -20),
                       int(Qt.AlignCenter | Qt.TextWordWrap), txt)
            return
        v = self._view()
        p.drawPixmap(v, self._pix, QRectF(0, 0, self._iw, self._ih))
        sel = self.sel.normalized()
        wr = self._to_widget(sel)
        # 选外压暗
        p.setBrush(DIM)
        p.setPen(Qt.NoPen)
        p.drawRect(QRectF(v.left(), v.top(), v.width(), wr.top() - v.top()))
        p.drawRect(QRectF(v.left(), wr.bottom(), v.width(), v.bottom() - wr.bottom()))
        p.drawRect(QRectF(v.left(), wr.top(), wr.left() - v.left(), wr.height()))
        p.drawRect(QRectF(wr.right(), wr.top(), v.right() - wr.right(), wr.height()))
        # 选框
        p.setBrush(Qt.NoBrush)
        p.setPen(QPen(ACC, 2))
        p.drawRect(wr)
        # 把手
        p.setPen(QPen(ACC, 2))
        p.setBrush(QColor('white'))
        for pt in self._handles(wr).values():
            p.drawRect(QRectF(pt.x() - 4.5, pt.y() - 4.5, 9, 9))
        # 提示文字
        p.setPen(QColor(255, 255, 255, 220))
        f = p.font()
        f.setPointSize(9)
        p.setFont(f)
        p.drawText(self.rect().adjusted(10, 6, -10, 0), Qt.AlignLeft | Qt.AlignTop,
                   '拖动方框移动、拖边角缩放；不框则为整幅')

    # ---------- 交互 ----------
    def mousePressEvent(self, ev):
        if not self._pix or ev.button() != Qt.LeftButton:
            return
        mode = self._hit(ev.position())
        self._anchor = self._to_img(ev.position())
        self._sel0 = QRectF(self.sel)
        if mode:
            self._mode = mode
        else:
            self._mode = 'new'
            self.sel = QRectF(self._anchor, self._anchor)
        self.update()

    def mouseMoveEvent(self, ev):
        if not self._pix:
            return
        if not self._mode:
            self._update_cursor(self._hit(ev.position()))
            return
        cur = self._to_img(ev.position())
        r = QRectF(self._sel0)
        if self._mode == 'move':
            dx = cur.x() - self._anchor.x()
            dy = cur.y() - self._anchor.y()
            nr = QRectF(r)
            nr.translate(dx, dy)
            # 限制在图内
            if nr.left() < 0:
                nr.moveLeft(0)
            if nr.top() < 0:
                nr.moveTop(0)
            if nr.right() > self._iw:
                nr.moveRight(self._iw)
            if nr.bottom() > self._ih:
                nr.moveBottom(self._ih)
            self.sel = nr
        elif self._mode == 'new':
            self.sel = QRectF(self._anchor, cur).normalized()
        else:
            left, top, right, bottom = r.left(), r.top(), r.right(), r.bottom()
            if 'l' in self._mode:
                left = cur.x()
            if 'r' in self._mode:
                right = cur.x()
            if 't' in self._mode:
                top = cur.y()
            if 'b' in self._mode:
                bottom = cur.y()
            self.sel = QRectF(QPointF(min(left, right), min(top, bottom)),
                              QPointF(max(left, right), max(top, bottom)))
        self.update()

    def mouseReleaseEvent(self, ev):
        if not self._mode:
            return
        self._mode = None
        r = self.sel.normalized()
        if r.width() < 16 or r.height() < 16:
            self.sel = QRectF(0, 0, self._iw, self._ih)
        else:
            self.sel = r
        self.update()
        self.selectionChanged.emit(self.selection())

    def _update_cursor(self, mode):
        if mode in ('tl', 'br'):
            self.setCursor(Qt.SizeFDiagCursor)
        elif mode in ('tr', 'bl'):
            self.setCursor(Qt.SizeBDiagCursor)
        elif mode in ('t', 'b'):
            self.setCursor(Qt.SizeVerCursor)
        elif mode in ('l', 'r'):
            self.setCursor(Qt.SizeHorCursor)
        elif mode == 'move':
            self.setCursor(Qt.SizeAllCursor)
        else:
            self.setCursor(Qt.CrossCursor)


class DropArea(QFrame):
    """拖拽导入区"""

    fileDropped = Signal(str)
    clicked = Signal()

    def __init__(self, parent=None):
        super().__init__(parent)
        self.setAcceptDrops(True)
        self.setFixedHeight(132)
        self.setCursor(Qt.PointingHandCursor)
        self._hot = False
        self.setStyleSheet(self._qss(False))

    def _qss(self, hot):
        bg = '#EAF1FE' if hot else '#FFFFFF'
        bd = '#2F6FED' if hot else '#C9CDD4'
        return ('QFrame{border:2px dashed %s; border-radius:10px; background:%s;}'
                % (bd, bg))

    def dragEnterEvent(self, ev):
        if ev.mimeData().hasUrls():
            ev.acceptProposedAction()
            self._hot = True
            self.setStyleSheet(self._qss(True))

    def dragLeaveEvent(self, ev):
        self._hot = False
        self.setStyleSheet(self._qss(False))

    def dropEvent(self, ev):
        self._hot = False
        self.setStyleSheet(self._qss(False))
        for url in ev.mimeData().urls():
            p = url.toLocalFile()
            if p:
                self.fileDropped.emit(p)
                break

    def mouseReleaseEvent(self, ev):
        self.clicked.emit()

    def paintEvent(self, ev):
        super().paintEvent(ev)
        p = QPainter(self)
        p.setPen(QColor('#262626'))
        f = p.font()
        f.setPointSize(11)
        f.setBold(True)
        p.setFont(f)
        p.drawText(self.rect().adjusted(0, 0, 0, -16), Qt.AlignCenter, '拖入视频文件')
        f.setPointSize(9)
        f.setBold(False)
        p.setFont(f)
        p.setPen(QColor('#8A8F99'))
        p.drawText(self.rect().adjusted(0, 22, 0, 0), Qt.AlignCenter,
                   '或点击选择 · mp4 / mov / mkv / avi')
