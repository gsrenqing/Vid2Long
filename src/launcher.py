# -*- coding: utf-8 -*-
"""打包入口（PyInstaller 用）

正常双击 → 图形界面。
带 --selftest <视频> 参数 → 不弹窗，直接跑一次拼接，把结果写进
exe 同目录的 selftest.log，用于验证打包后 cv2/numpy 是否正常。
"""

import os
import sys
import traceback


def _log_dir():
    if getattr(sys, 'frozen', False):
        return os.path.dirname(sys.executable)
    return os.path.dirname(os.path.abspath(__file__))


def selftest(video):
    from video2long import __version__, core

    out = os.path.join(_log_dir(), 'selftest.log')
    lines = ['版本 %s' % __version__]
    verdict = 'PASS'
    try:
        info = core.probe(video)
        lines.append('视频 %s' % info)
        res = core.stitch(video, (0, 0, info['width'], info['height']),
                          0, min(info['duration'], 12), axis='v', step=6)
        img = res['image']
        lines.append('输出 %dx%d 用时 %.1fs 质量 %s %s'
                     % (img.shape[1], img.shape[0], res['elapsed'],
                        res['report']['level'], res['report']['reasons']))
        png = os.path.join(_log_dir(), 'selftest_out.png')
        core.save_image(img, png)
        lines.append('已导出 %s' % png)
        # 分级：跑通且质量无告警才算 PASS；能跑出图但有质量提示记 WARN；
        # 图比源视频还矮（等于没拼上东西）也记 WARN，不至于让人以为正常。
        if res['report']['level'] != 'ok':
            verdict = 'WARN'
        if img.shape[0] <= info['height'] * 1.02:
            verdict = 'WARN'
            lines.append('注意：输出高度没有明显超过单帧高度，可能没拼上')
    except Exception:
        verdict = 'FAIL'
        lines.append(traceback.format_exc())
    lines.insert(1, 'SELFTEST %s' % verdict)
    with open(out, 'w', encoding='utf-8') as fh:
        fh.write('\n'.join(lines))
    return 0 if verdict != 'FAIL' else 1


def _upd_log(text):
    p = os.path.join(_log_dir(), 'upd.log')
    with open(p, 'a', encoding='utf-8') as fh:
        fh.write(text + '\n')


def updguard():
    """打印升级预检三态：本体路径、本目录可写否、对照目录可写否"""
    from video2long import updater
    lines = ['本体 %s' % updater.exe_path(), 'frozen=%s' % updater.is_frozen()]
    ok, why = updater.can_auto_replace()
    lines.append('本目录可替换=%s %s' % (ok, why))
    lines.append('升级源=%s' % (updater.source_list() or '未配置'))
    _upd_log('[updguard]\n' + '\n'.join(lines))
    return 0


def updcheck(base=''):
    """只查不装：命中哪个源、远端版本、是否更新、下载地址"""
    from video2long import updater
    lines = ['本地 %s' % updater.APP_VERSION]
    if base:
        updater.set_custom_base(base)
        lines.append('自定义源 %s' % base)
    try:
        info = updater.fetch_version()
        lines.append('远端 %s（%s）' % (info['version'], info['src']))
        lines.append('有更新=%s' % updater.is_newer(info['version']))
        lines.append('下载 %s' % info['url'])
        lines.append('说明 %s' % (info.get('note') or ''))
        ok, why = updater.can_auto_replace()
        lines.append('可自动替换=%s %s' % (ok, why))
    except Exception as exc:  # noqa: BLE001
        lines.append('失败 %s' % exc)
    _upd_log('[updcheck]\n' + '\n'.join(lines))
    return 0


def updinstall(base=''):
    """演练用：查 → 下载 → 普通替换，全程无弹窗（仅可写目录可用）"""
    from video2long import updater
    lines = ['本地 %s' % updater.APP_VERSION]
    if base:
        updater.set_custom_base(base)
    try:
        info = updater.fetch_version()
        lines.append('远端 %s（%s）' % (info['version'], info['src']))
        if not updater.is_newer(info['version']):
            lines.append('无更新，退出')
            _upd_log('[updinstall]\n' + '\n'.join(lines))
            return 0
        ok, why = updater.can_auto_replace()
        lines.append('可自动替换=%s %s' % (ok, why))
        if not ok:
            _upd_log('[updinstall]\n' + '\n'.join(lines))
            return 2
        target = updater.stage_path(info['version'])
        size = updater.download(info['url'], target)
        lines.append('已下载 %d 字节 → %s' % (size, target))
        ok2 = updater.install_inplace(target)
        lines.append('install_inplace=%s' % ok2)
        _upd_log('[updinstall]\n' + '\n'.join(lines))
        return 0 if ok2 else 5
    except Exception as exc:  # noqa: BLE001
        lines.append('失败 %s' % exc)
        _upd_log('[updinstall]\n' + '\n'.join(lines))
        return 3


def apply_update(target, old_pid):
    from video2long import updater
    return updater.apply_update(target, old_pid)


def run():
    argv = sys.argv[1:]
    if argv and argv[0] == '--selftest':
        video = argv[1] if len(argv) > 1 else ''
        sys.exit(selftest(video))
    if argv and argv[0] == '--updguard':
        sys.exit(updguard())
    if argv and argv[0] == '--updcheck':
        sys.exit(updcheck(argv[1] if len(argv) > 1 else ''))
    if argv and argv[0] == '--updinstall':
        sys.exit(updinstall(argv[1] if len(argv) > 1 else ''))
    if argv and argv[0] == '--apply-update':
        target = argv[1] if len(argv) > 1 else ''
        pid = argv[2] if len(argv) > 2 else '0'
        sys.exit(apply_update(target, pid))
    from video2long.main import main
    main()


if __name__ == '__main__':
    run()
