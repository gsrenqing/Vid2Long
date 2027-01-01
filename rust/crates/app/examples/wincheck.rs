//! 一次性诊断：分段打印 WinHTTP 各步骤与错误码，定位卡在哪一步。
//! 用法：wincheck.exe [url]
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Networking::WinHttp::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn main() {
    let url = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "https://gitee.com/oldnewbie/video-to-long-image/raw/main/update.json".into());
    let rest = url.strip_prefix("https://").expect("https only");
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    println!("host={host} path={path}");
    unsafe {
        let session = WinHttpOpen(
            wide("v2l-wincheck").as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        println!("open session ok={}", !session.is_null());
        let r = WinHttpSetTimeouts(session, 8000, 8000, 8000, 8000);
        println!("set timeouts ret={r} err={}", GetLastError());
        let t0 = std::time::Instant::now();
        let connect = WinHttpConnect(session, wide(host).as_ptr(), 443, 0);
        println!("connect ok={} t={:?} err={}", !connect.is_null(), t0.elapsed(), GetLastError());
        let request = WinHttpOpenRequest(
            connect,
            wide("GET").as_ptr(),
            wide(path).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        println!("request ok={} err={}", !request.is_null(), GetLastError());
        let t1 = std::time::Instant::now();
        let ok = WinHttpSendRequest(request, std::ptr::null(), 0, std::ptr::null_mut(), 0, 0, 0);
        println!("send ok={} t={:?} err={}", ok != 0, t1.elapsed(), GetLastError());
        if ok != 0 {
            let t2 = std::time::Instant::now();
            let ok2 = WinHttpReceiveResponse(request, std::ptr::null_mut());
            println!("recv ok={} t={:?} err={}", ok2 != 0, t2.elapsed(), GetLastError());
            let mut code = 0u32;
            let mut len = std::mem::size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                &mut code as *mut u32 as *mut _,
                &mut len,
                std::ptr::null_mut(),
            );
            println!("status={code}");
        }
    }
}
