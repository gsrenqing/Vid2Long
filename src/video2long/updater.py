# -*- coding: utf-8 -*-
"""在线升级：检查版本 → 预检可写性 → 下载校验 → 普通/提权替换。

形态照 `各种坑及避坑经验/12-单文件exe在线升级（可写性前检+提权替换）交接备忘.md`：
  · 预检不通过就不下载、不退出，直接让用户指定下载位置；
  · 任何失败分支都先把旧版本拉起来；
  · 提权只用于这一次替换，替换完用 explorer 拉起，让本体回到普通权限。
"""

import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.request
import urllib.parse
import ctypes

APP_NAME = '视频转长图'
APP_EXE = '视频转长图.exe'
APP_VERSION = '1.2.0'

# 升级通道：仓库 dist/ 下放 version.txt（三行：版本号 / 文件名 / 说明）与 视频转长图.exe
# 地址形如 https://gitee.com/<owner>/<repo>/raw/<branch>/dist/
# Gitee 是主仓（唯一维护），GitHub 只作备用域：国内 raw.githubusercontent.com 常超时。
SOURCES = [
    ('Gitee', 'https://gitee.com/oldnewbie/video-to-long-image/raw/main/dist/'),
    ('GitHub', 'https://raw.githubusercontent.com/gsrenqing/video-to-long-image/main/dist/'),
]

MIN_BYTES = 2 * 1024 * 1024      # 单文件成品 30 MB 上下，2 MB 下限足够拦 404 页面
RETRY_TIMES = 60
UA = 'Video2Long-Updater/%s' % APP_VERSION


# ---------------------------------------------------------------- 配置
def config_path():
    base = os.environ.get('LOCALAPPDATA') or tempfile.gettempdir()
    d = os.path.join(base, APP_NAME)
    return os.path.join(d, 'config.json')


def load_config():
    try:
        with open(config_path(), 'r', encoding='utf-8') as f:
            return json.load(f)
    except Exception:  # noqa: BLE001
        return {}


def save_config(cfg):
    p = config_path()
    try:
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, 'w', encoding='utf-8') as f:
            json.dump(cfg, f, ensure_ascii=False, indent=2)
        return True
    except Exception:  # noqa: BLE001
        return False


def source_list():
    """自定义地址（演练/临时改源用）排最前，其次 Gitee、GitHub"""
    out = []
    custom = (load_config().get('update_base') or '').strip()
    if custom:
        out.append(('自定义', custom))
    for name, base in SOURCES:
        if (base or '').strip():
            out.append((name, base.strip()))
    return out


def set_custom_base(url):
    cfg = load_config()
    if url:
        cfg['update_base'] = url
    else:
        cfg.pop('update_base', None)
    return save_config(cfg)


# ---------------------------------------------------------------- 版本
def parse_version(s):
    s = (s or '').strip().lstrip('vV')
    parts = []
    for seg in s.split('.')[:3]:
        num = ''
        for ch in seg:
            if ch.isdigit():
                num += ch
            else:
                break
        parts.append(int(num) if num else 0)
    while len(parts) < 3:
        parts.append(0)
    return tuple(parts)


def is_newer(remote, local=None):
    return parse_version(remote) > parse_version(local or APP_VERSION)


# ---------------------------------------------------------------- 网络
def _q(url):
    """仓库里的文件名是中文，urllib 只吃 ASCII，路径得先转义"""
    return urllib.parse.quote(url, safe=':/?&=%~+#')


def _get(url, timeout=10):
    req = urllib.request.Request(_q(url), headers={
        'User-Agent': UA,
        'Cache-Control': 'no-cache, no-store',
        'Pragma': 'no-cache',
    })
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        code = getattr(resp, 'status', 200)
        if code != 200:
            raise IOError('HTTP %s' % code)
        return resp.read()


def fetch_version():
    """依次试各源，返回 dict(version, file, note, src, url, base)。

    全部失败时抛 RuntimeError，附每家失败原因。
    """
    srcs = source_list()
    if not srcs:
        raise RuntimeError('尚未配置升级地址（仓库 dist/ 目录的地址）。\n'
                           '在 config.json 里填 update_base，或修改 updater.py 的 SOURCES。')
    errs = []
    for name, base in srcs:
        if not base.endswith('/'):
            base += '/'
        try:
            raw = _get(base + 'version.txt', timeout=8).decode('utf-8-sig', 'replace')
            lines = [x.strip() for x in raw.replace('\r', '').split('\n')]
            ver = lines[0] if lines else ''
            if not ver or not any(c.isdigit() for c in ver):
                raise ValueError('version.txt 首行不是版本号')
            fname = lines[1] if len(lines) > 1 and lines[1] else APP_EXE
            note = lines[2] if len(lines) > 2 else ''
            # 第二行可以写 dist/ 下的相对文件名，也可以写完整直链。成品 100MB
            # 上下，Gitee 对仓库里的大文件 raw 访问会 403，所以正式包放在发行版
            # 附件上，version.txt 这里直接给发行版下载地址。
            if fname.lower().startswith(('http://', 'https://')):
                url = fname
                fname = url.rstrip('/').split('/')[-1] or APP_EXE
            else:
                url = base + fname
            return {'version': ver, 'file': fname, 'note': note,
                    'src': name, 'base': base, 'url': url}
        except Exception as exc:  # noqa: BLE001
            errs.append('%s：%s' % (name, exc))
    raise RuntimeError('连不上升级服务器。\n' + '\n'.join(errs))


# ---------------------------------------------------------------- 预检
def exe_path():
    return os.path.abspath(sys.executable)


def is_frozen():
    return bool(getattr(sys, 'frozen', False))


def can_auto_replace():
    """判据是目录 ACL + 本体只读属性，不是盘符。返回 (能否, 原因)"""
    if not is_frozen():
        return False, '当前是源码运行，没有可替换的本体 exe'
    exe = exe_path()
    d = os.path.dirname(exe)
    if not os.path.isdir(d):
        return False, '目录不存在：%s' % d
    try:
        if os.stat(exe).st_file_attributes & 0x1:      # FILE_ATTRIBUTE_READONLY
            return False, '本体文件带只读属性'
    except Exception:  # noqa: BLE001
        pass
    probe = os.path.join(d, '.wr_probe_%s.tmp' % os.urandom(4).hex())
    try:
        with open(probe, 'wb') as f:
            f.write(b'\0')
        return True, ''
    except PermissionError:
        return False, '需要管理员权限'
    except Exception as exc:  # noqa: BLE001
        return False, str(exc)
    finally:
        try:
            if os.path.exists(probe):
                os.remove(probe)
        except Exception:  # noqa: BLE001
            pass


# ---------------------------------------------------------------- 下载
def _try_remove(path, n=8):
    """删不掉通常是杀软刚扫完还没放手，等一下重试；只读属性先摘掉"""
    for _ in range(n):
        try:
            if not os.path.exists(path):
                return True
            os.chmod(path, 0o666)
            os.remove(path)
            return True
        except Exception:  # noqa: BLE001
            time.sleep(0.35)
    return False


def download(url, target, progress=None):
    """下到 target；体积不足或不是 PE 就删掉抛错（404 页面也返回 200）"""
    d = os.path.dirname(target)
    if d:
        os.makedirs(d, exist_ok=True)
    _try_remove(target)
    try:
        # 直接写目标文件，不走 .part 再改名：安全软件实时扫描会在改名瞬间
        # 锁住新落地的 exe，os.replace 报 WinError 5（实测）。
        # PE 头也边写边记，下完不再二次打开文件 —— 落地瞬间常常被独占扫描。
        first = b''
        with urllib.request.urlopen(urllib.request.Request(_q(url), headers={'User-Agent': UA}),
                                   timeout=30) as resp, open(target, 'wb') as f:
            total = int(resp.headers.get('Content-Length') or 0)
            got = 0
            while True:
                chunk = resp.read(262144)
                if not chunk:
                    break
                f.write(chunk)
                got += len(chunk)
                if len(first) < 2:
                    first = (first + chunk)[:2]
                if progress and total:
                    progress(min(100, int(got * 100 / total)))
        size = got
        if size < MIN_BYTES:
            raise IOError('下载体积异常（%d 字节）' % size)
        if first[:2] != b'MZ':
            raise IOError('下载内容不是 PE 可执行文件（多半是 404 页面）')
        return size
    except Exception:
        _try_remove(target)
        raise


# ---------------------------------------------------------------- 替换
def _script_path():
    return os.path.join(tempfile.gettempdir(), 'v2l_update_%d.cmd' % int(time.time()))


def stage_path(version=''):
    """新版落地位置：本体同目录、带版本号。

    · 不落 %TEMP%：那里的新 exe 容易被安全软件当可疑文件清掉；
    · 名字带版本：多次下载不会互相覆盖，也避开上一次残留被占用写不进去。
    """
    d = os.path.dirname(exe_path())
    tag = (version or 'tmp').replace('/', '_')
    return os.path.join(d, '%s_v%s.new.exe' % (APP_NAME, tag))


def _write_script(lines):
    p = _script_path()
    with open(p, 'w', encoding='utf-8', newline='\r\n') as f:
        f.write('\n'.join(lines) + '\n')
    return p


def _launch_lines(cur, new):
    """等本体退出 → 覆盖 → 拉起 → 自删；60 秒没覆盖成功就先拉回旧版"""
    d = os.path.dirname(cur)
    log = '%TEMP%\\v2l_update.log'
    return [
        'chcp 65001 >nul',
        'set n=0',
        ':wait',
        'ping -n 2 127.0.0.1 >nul',
        'copy /y "%s" "%s" >> "%s" 2>&1' % (new, cur, log),
        'if errorlevel 1 goto retry',
        'echo [%%TIME%%] copied >> "%s"' % log,
    ], d


def _ulog(msg):
    try:
        with open(os.path.join(tempfile.gettempdir(), 'v2l_update.log'), 'a',
                  encoding='utf-8') as f:
            f.write('[%s] %s\n' % (time.strftime('%H:%M:%S'), msg))
    except Exception:  # noqa: BLE001
        pass


def install_inplace(new_exe):
    """可写目录的就地升级：让新 exe 自己去覆盖旧本体。

    为什么不写 cmd 脚本等旧进程退出：PyInstaller 单文件启动器把子进程挂在
    自己的 Job 上，本体一退出 Job 关闭、脚本被一起杀掉（实测连日志都不留）。
    改成「新 exe 带 --apply-update 启动，等旧 PID 消失后复制自己到原路径」，
    全程在自己进程里，发不发动得起来、copy 成不成功都写日志，可查。
    """
    cur = exe_path()
    pid = os.getpid()
    params = '--apply-update "%s" %d' % (cur, pid)
    _ulog('install_inplace: new=%s cur=%s pid=%d' % (new_exe, cur, pid))
    # 刚落地的 exe 可能还在被安全软件扫描，启动会拒绝访问，隔一会儿再试
    for attempt in range(12):
        try:
            rc = ctypes.windll.shell32.ShellExecuteW(
                None, 'open', new_exe, params, os.path.dirname(new_exe), 0)
            if rc > 32:
                _ulog('shell 启动新 exe 成功 rc=%s（第 %d 次）' % (rc, attempt + 1))
                return True
            _ulog('shell 启动失败 rc=%s（第 %d 次）' % (rc, attempt + 1))
        except Exception as exc:  # noqa: BLE001
            _ulog('shell 启动异常 %s（第 %d 次）' % (exc, attempt + 1))
        time.sleep(0.6)
    try:
        subprocess.Popen([new_exe, '--apply-update', cur, str(pid)],
                         creationflags=0x00000008 | 0x01000000,
                         close_fds=True)
        _ulog('Popen 启动新 exe 成功')
        return True
    except Exception as exc:  # noqa: BLE001
        _ulog('Popen 启动失败 %s' % exc)
        return False


def _wait_pid(pid, timeout=40):
    SYNCHRONIZE = 0x00100000
    h = ctypes.windll.kernel32.OpenProcess(SYNCHRONIZE, False, int(pid))
    if not h:
        return
    ctypes.windll.kernel32.WaitForSingleObject(h, int(timeout * 1000))
    ctypes.windll.kernel32.CloseHandle(h)


def apply_update(target, old_pid):
    """新 exe 的自我安装：等旧进程退出 → 覆盖原路径 → 拉起新版"""
    import shutil
    me = exe_path()
    _ulog('apply_update: me=%s target=%s old_pid=%s' % (me, target, old_pid))
    _wait_pid(old_pid, 40)
    ok = False
    for i in range(20):
        try:
            shutil.copy2(me, target)
            ok = True
            _ulog('apply_update: 第 %d 次覆盖成功' % (i + 1))
            break
        except Exception as exc:  # noqa: BLE001
            _ulog('apply_update: 第 %d 次覆盖失败 %s' % (i + 1, exc))
            time.sleep(0.5)
    if not ok:
        _ulog('apply_update: 覆盖始终失败，直接以新版继续运行')
    try:
        subprocess.Popen([target], cwd=os.path.dirname(target),
                         creationflags=0x00000008)
    except Exception as exc:  # noqa: BLE001
        _ulog('apply_update: 拉起新版失败 %s' % exc)
    return 0 if ok else 4


def cleanup_stage():
    """新本体起来后顺手删掉自己那份 .new.exe（自己删不掉自己，得由新版来删）"""
    import glob
    try:
        me = os.path.abspath(exe_path())
        d = os.path.dirname(me)
        for p in glob.glob(os.path.join(d, '%s_v*.new.exe' % APP_NAME)):
            if os.path.abspath(p) == me:
                continue
            if _try_remove(p, n=3):
                _ulog('cleanup_stage: 已删除 %s' % p)
    except Exception:  # noqa: BLE001
        pass


def replace_elevated(new_exe):
    """无写权限目录：runas 提权替换，替换完用 explorer 拉起（回到普通权限）。

    返回 (是否发出, 说明)；UAC 被拒时 ShellExecuteW 返回 <=32（常见 5），不是抛错。
    """
    cur = exe_path()
    head, d = _launch_lines(cur, new_exe)
    tail = [
        'explorer.exe "%s"' % cur,                   # ★ 借资源管理器回到普通权限
        'del "%s" >nul 2>nul' % new_exe,
        '(goto) 2>nul & del "%~f0"',
        'exit /b',
        ':retry',
        'set /a n+=1',
        'if %%n%% LSS %d goto wait' % RETRY_TIMES,
        'echo [%%TIME%%] elev retry exhausted >> "%s"' % ('%TEMP%\\v2l_update.log'),
        'del "%s" >nul 2>nul' % new_exe,
        'explorer.exe "%s"' % cur,                   # 失败也要把旧版拉回来
        '(goto) 2>nul & del "%~f0"',
        'exit /b',
    ]
    bat = _write_script(head + tail)
    rc = ctypes.windll.shell32.ShellExecuteW(None, 'runas', 'cmd.exe',
                                             '/c "%s"' % bat, None, 0)
    if rc > 32:
        return True, ''
    if rc == 5:
        return False, '已在 UAC 授权窗口点了「否」，未做任何改动'
    return False, '请求管理员权限失败（返回码 %s）' % rc


def reveal(path):
    """在资源管理器里定位文件，便于用户手动替换"""
    try:
        subprocess.Popen(['explorer', '/select,', path])
        return True
    except Exception:  # noqa: BLE001
        return False
