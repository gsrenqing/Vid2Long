# -*- coding: utf-8 -*-
"""入口"""

import os
import sys

from PySide6.QtCore import Qt
from PySide6.QtGui import QFont, QIcon
from PySide6.QtWidgets import QApplication

from .ui_main import MainWindow

QSS = """
QWidget { font-family: "微软雅黑"; font-size: 12px; color: #262626; }
QMainWindow, QDialog { background: #F2F3F5; }
QPushButton {
    background: #FFFFFF; border: 1px solid #C9CDD4; border-radius: 7px;
    padding: 5px 10px;
}
QPushButton:hover { border-color: #2F6FED; color: #2F6FED; }
QPushButton:disabled { color: #B0B4BC; border-color: #E1E4EA; }
QPushButton#primary {
    background: #C0392B; color: #FFFFFF; border: none; border-radius: 9px;
    font-size: 15px; font-weight: bold;
}
QPushButton#primary:hover { background: #A93226; }
QPushButton#primary:disabled { background: #D9A9A3; }
QLineEdit, QSpinBox, QDoubleSpinBox, QComboBox {
    background: #FFFFFF; border: 1px solid #C9CDD4; border-radius: 6px; padding: 3px 6px;
}
QGroupBox {
    border: 1px solid #E1E4EA; border-radius: 8px; margin-top: 8px; padding-top: 6px;
    background: #FFFFFF;
}
QGroupBox::title { subcontrol-origin: margin; left: 8px; color: #8A8F99; }
QListWidget { background: #FFFFFF; border: 1px solid #E1E4EA; border-radius: 8px; }
QProgressBar {
    border: 1px solid #E1E4EA; border-radius: 8px; background: #FFFFFF;
    text-align: center; height: 16px;
}
QProgressBar::chunk { background: #2F6FED; border-radius: 7px; }
QSlider::groove:horizontal { height: 6px; background: #E1E4EA; border-radius: 3px; }
QSlider::handle:horizontal {
    width: 14px; height: 14px; margin: -5px 0; border-radius: 7px;
    background: #FFFFFF; border: 2px solid #2F6FED;
}
QSlider::sub-page:horizontal { background: #2F6FED; border-radius: 3px; }
"""


def icon_path():
    """找程序图标：打包后随 exe 一起解出，源码运行时用包内 icon.ico。"""
    cands = []
    base = getattr(sys, '_MEIPASS', None)
    if base:
        cands.append(os.path.join(base, 'icon.ico'))
    here = os.path.dirname(os.path.abspath(__file__))
    cands.append(os.path.join(here, 'icon.ico'))
    cands.append(os.path.join(os.path.dirname(here), 'icon.ico'))
    for c in cands:
        if os.path.isfile(c):
            return c
    return None


def main():
    QApplication.setAttribute(Qt.AA_UseHighDpiPixmaps, True)
    app = QApplication(sys.argv)
    app.setApplicationName('视频转长图')
    app.setFont(QFont('微软雅黑', 9))
    app.setStyleSheet(QSS)
    try:                      # 刚升级完的话，把同目录里自己那份 .new.exe 清掉
        from . import updater
        updater.cleanup_stage()
    except Exception:  # noqa: BLE001
        pass
    ic = icon_path()
    if ic:
        app.setWindowIcon(QIcon(ic))
    win = MainWindow()
    if ic:
        win.setWindowIcon(QIcon(ic))
    win.show()
    sys.exit(app.exec())


if __name__ == '__main__':
    main()
