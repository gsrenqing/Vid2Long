//! 取消令牌：从 UI 一路传到每个循环与并行闭包。
//!
//! 约定见计划 §4.5：不用强杀线程，Rust 没有 `QThread::terminate` 的安全等价物。
//! FFmpeg 侧另有 `interrupt_callback` 关联同一个令牌，让阻塞读尽早返回。

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// 请求取消。可重复调用。
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// 新一轮作业要复用同一令牌时调用（不要跨 SourceId 复用，见 §4.6 帧缓存规则）。
    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }

    /// 交给 C 侧做 interrupt_callback：指向 AtomicBool 内部那一个字节。
    /// 只在 `is_cancelled` 读，不写，因此是只读共享。
    pub fn raw_ptr(&self) -> *const u8 {
        self.0.as_ptr() as *const u8
    }

    /// 取消时返回 `Err(Cancelled)`，用于 `?` 链路短路。
    pub fn check(&self) -> Result<(), Cancelled> {
        if self.is_cancelled() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("已取消")
    }
}

impl std::error::Error for Cancelled {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_roundtrip() {
        let t = CancelToken::new();
        assert!(!t.is_cancelled());
        assert!(t.check().is_ok());
        t.cancel();
        assert!(t.is_cancelled());
        assert!(t.check().is_err());
        t.reset();
        assert!(!t.is_cancelled());
    }

    #[test]
    fn clone_shares_state() {
        let a = CancelToken::new();
        let b = a.clone();
        a.cancel();
        assert!(b.is_cancelled(), "clone 必须共享同一个标志");
    }

    #[test]
    fn raw_ptr_is_stable_and_zero_until_cancel() {
        let t = CancelToken::new();
        let p = t.raw_ptr();
        assert!(!p.is_null());
        assert_eq!(unsafe { *p }, 0, "未取消时该字节应为 0");
        t.cancel();
        assert_ne!(unsafe { *p }, 0, "取消后该字节应非 0");
    }
}
