# -*- coding: utf-8 -*-
"""关于窗口 + 检查升级流程"""

import os
import tempfile

from PySide6.QtCore import Qt
from PySide6.QtGui import QPixmap
from PySide6.QtWidgets import (QApplication, QDialog, QVBoxLayout, QHBoxLayout, QLabel,
                               QPushButton, QLineEdit, QFileDialog, QMessageBox,
                               QInputDialog, QProgressDialog, QFrame)

from . import updater

COPYRIGHT = '༺格桑仁青༻及OldNewbie借助豆包编写，2026年12月·甘孜藏族自治州'


def _icon_path():
    return os.path.join(os.path.dirname(os.path.abspath(__file__)), 'icon.png')


def _sym_rich(s):
    """༺ ༻ 是藏文区的括号符号。

    早先怕雅黑没字形、套了 Microsoft Himalaya 单独渲染，实测那套字形在
    15px 下糊成两个小圈、基线还偏低；Windows 会给缺失字形做字体回退，
    正文雅黑直接输出反而清楚、与汉字对齐。所以这里原样返回。
    """
    return s


class SaveToDialog(QDialog):
    """无写权限时的出口：直接让用户指定下载位置（备忘 4.5 的表）"""

    def __init__(self, parent, info, why):
        super().__init__(parent)
        self.setWindowTitle('升级 - 指定下载位置')
        self.setMinimumWidth(520)
        self.chosen = ''
        v = QVBoxLayout(self)
        v.setContentsMargins(16, 14, 16, 14)
        v.setSpacing(8)

        lb = QLabel('发现新版本 <b>%s</b>（当前 %s）' % (info['version'], updater.APP_VERSION))
        v.addWidget(lb)
        v.addWidget(QLabel('来源：%s' % info['src']))
        note = (info.get('note') or '（无版本说明）').replace('\r', ' ').replace('\n', ' ')
        lb_note = QLabel(note)
        lb_note.setWordWrap(True)
        lb_note.setStyleSheet('color:#5A5F66;')
        v.addWidget(lb_note)

        line = QFrame()
        line.setFrameShape(QFrame.HLine)
        line.setStyleSheet('color:#E6E8EB;')
        v.addWidget(line)

        key = QLabel('程序当前所处路径无权限自动替换（%s），请指定下载位置，'
                     '待下载完成后以管理员权限手动替换旧程序。' % (why or '权限不足'))
        key.setWordWrap(True)
        key.setStyleSheet('color:#B4552B;')
        v.addWidget(key)

        row = QHBoxLayout()
        self.ed = QLineEdit()
        base = os.environ.get('LOCALAPPDATA') or tempfile.gettempdir()
        self.ed.setText(os.path.join(base, updater.APP_NAME))
        b = QPushButton('浏览…')
        b.clicked.connect(self._browse)
        row.addWidget(self.ed, 1)
        row.addWidget(b)
        v.addLayout(row)

        btns = QHBoxLayout()
        btns.addStretch(1)
        ok = QPushButton('确定')
        ok.setObjectName('primary')
        ok.clicked.connect(self._ok)
        cancel = QPushButton('取消')
        cancel.clicked.connect(self.reject)
        btns.addWidget(ok)
        btns.addWidget(cancel)
        v.addLayout(btns)

    def _browse(self):
        d = QFileDialog.getExistingDirectory(self, '选择下载位置', self.ed.text())
        if d:
            self.ed.setText(d)

    def _ok(self):
        p = self.ed.text().strip()
        if not p:
            QMessageBox.information(self, '指定下载位置', '请填写一个目录。')
            return
        try:
            os.makedirs(p, exist_ok=True)      # 只有点确定才建目录
        except Exception as exc:  # noqa: BLE001
            QMessageBox.warning(self, '指定下载位置', '建目录失败：%s' % exc)
            return
        self.chosen = p
        self.accept()


def _progress_dialog(parent, title):
    dlg = QProgressDialog('正在下载…', '取消', 0, 100, parent)
    dlg.setWindowTitle(title)
    dlg.setWindowModality(Qt.WindowModal)
    dlg.setMinimumDuration(0)
    dlg.setAutoClose(False)
    dlg.setAutoReset(False)
    dlg.show()
    return dlg


def _download(parent, info, target):
    dlg = _progress_dialog(parent, '下载新版本')
    ok = {'v': True}

    def prog(v):
        dlg.setValue(v)
        QApplication.processEvents()
        if dlg.wasCanceled():
            ok['v'] = False

    try:
        size = updater.download(info['url'], target, progress=prog)
        dlg.setValue(100)
        dlg.close()
        return size, None
    except Exception as exc:  # noqa: BLE001
        dlg.close()
        return 0, str(exc)


def check_and_update(parent):
    """检查 → 预检 → 下载 → 替换。全部就地弹窗，不抛异常。"""
    app = QApplication.instance()
    QApplication.setOverrideCursor(Qt.WaitCursor)
    try:
        info = updater.fetch_version()
    except Exception as exc:  # noqa: BLE001
        QApplication.restoreOverrideCursor()
        QMessageBox.warning(parent, '检查升级', str(exc))
        return
    QApplication.restoreOverrideCursor()

    if not updater.is_newer(info['version']):
        QMessageBox.information(parent, '检查升级',
                                '已是最新版本 %s（来源：%s）'
                                % (updater.APP_VERSION, info['src']))
        return

    ok, why = updater.can_auto_replace()
    note = (info.get('note') or '').replace('\r', ' ').replace('\n', ' ')

    # —— 不能自动替换：直接进「指定下载位置」，不做预告
    if not ok:
        dlg = SaveToDialog(parent, info, why)
        if dlg.exec() != QDialog.Accepted:
            return
        target = os.path.join(dlg.chosen, '%s_%s.exe' % (updater.APP_NAME, info['version']))
        size, err = _download(parent, info, target)
        if err:
            QMessageBox.warning(parent, '下载失败', '%s\n\n旧版未做任何改动，可继续使用。' % err)
            return
        r = QMessageBox.question(
            parent, '管理员权限替换',
            '已下载 %s（%.1f MB）：\n%s\n\n现在尝试用管理员权限替换旧程序吗？\n'
            '（会弹一次 UAC 授权窗口）' % (info['version'], size / 1048576.0, target))
        if r == QMessageBox.Yes:
            sent, msg = updater.replace_elevated(target)
            if sent:
                QApplication.quit()
                return
            QMessageBox.information(parent, '替换', msg)
        updater.reveal(target)
        return

    # —— 可自动替换
    if QMessageBox.question(
            parent, '发现新版本',
            '发现新版本 %s（当前 %s）\n来源：%s\n%s\n\n现在下载并升级吗？'
            % (info['version'], updater.APP_VERSION, info['src'], note)) != QMessageBox.Yes:
        return
    target = updater.stage_path(info['version'])
    size, err = _download(parent, info, target)
    if err:
        QMessageBox.warning(parent, '下载失败', '%s\n\n旧版未做任何改动，可继续使用。' % err)
        return
    if updater.install_inplace(target):
        QMessageBox.information(parent, '升级',
                                '已下载 %s，程序即将退出并自动替换，随后自动重新启动。'
                                % info['version'])
        QApplication.quit()
    else:
        QMessageBox.warning(parent, '升级',
                            '无法启动新版程序完成替换，已下载到：\n%s\n'
                            '可以手动把它复制到程序目录并改名替换。' % target)
        updater.reveal(target)


class AboutDialog(QDialog):
    def __init__(self, parent=None):
        super().__init__(parent)
        self.setWindowTitle('关于 · %s' % updater.APP_NAME)
        self.setFixedWidth(460)
        v = QVBoxLayout(self)
        v.setContentsMargins(20, 18, 20, 16)
        v.setSpacing(10)

        row = QHBoxLayout()
        row.setSpacing(14)
        ic = QLabel()
        p = _icon_path()
        if os.path.isfile(p):
            pm = QPixmap(p).scaled(64, 64, Qt.KeepAspectRatio, Qt.SmoothTransformation)
            ic.setPixmap(pm)
            ic.setFixedSize(64, 64)
        row.addWidget(ic)

        col = QVBoxLayout()
        col.setSpacing(2)
        name = QLabel('<b style="font-size:15px;">%s</b>' % updater.APP_NAME)
        ver = QLabel('版本 %s' % updater.APP_VERSION)
        ver.setStyleSheet('color:#5A5F66;')
        col.addWidget(name)
        col.addWidget(ver)
        row.addLayout(col, 1)
        v.addLayout(row)

        desc = QLabel('将垂直或水平滑动/滚动/摇拍/移拍视频，自动截取拼接为一张完整长图')
        desc.setStyleSheet('color:#3C3F45;')
        desc.setWordWrap(True)
        desc.setAlignment(Qt.AlignHCenter)
        v.addWidget(desc)

        line = QFrame()
        line.setFrameShape(QFrame.HLine)
        line.setStyleSheet('color:#E6E8EB;')
        v.addWidget(line)

        cp = QLabel()
        cp.setTextFormat(Qt.RichText)
        # 版权行：去掉"版权："前缀和中间的逗号，署名与时间地点折两行，整体居中
        cp.setText('<div style="line-height:150%%;">%s<br>%s</div>'
                   % (_sym_rich('༺格桑仁青༻及OldNewbie借助豆包编写'),
                      '2026年12月·甘孜藏族自治州'))
        cp.setWordWrap(True)
        cp.setAlignment(Qt.AlignHCenter)
        cp.setStyleSheet('color:#3C3F45;')
        v.addWidget(cp)

        btns = QHBoxLayout()
        btns.addStretch(1)
        self.btn_check = QPushButton('检查升级')
        self.btn_check.clicked.connect(self._check)
        btn_close = QPushButton('关闭')
        btn_close.clicked.connect(self.accept)
        btns.addWidget(self.btn_check)
        btns.addWidget(btn_close)
        btns.addStretch(1)
        v.addLayout(btns)

        if not updater.is_frozen():
            self.btn_check.setToolTip('源码运行时不能替换本体，仅能查版本')

    def _check(self):
        self.setEnabled(False)
        try:
            check_and_update(self)
        finally:
            self.setEnabled(True)
