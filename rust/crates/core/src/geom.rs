//! 旋转映射。计划 §4.6：**旋转只在 `decode → oriented ROI` 边界应用一次**，
//! 预览、内核、导出共用同一方向约定。这里给出唯一实现，别处不许各转一次。

use crate::types::Rotation;

/// 把源方向的像素块旋转成"正向观看"方向。
///
/// `pb` 是单像素字节数（Gray8 = 1，Bgr24 = 3），这样灰度与彩色走同一条路径
/// —— 契约要求二者的旋转/缩放不能分叉。
///
/// 返回 `(data, new_w, new_h)`。
pub fn rotate(src: &[u8], w: usize, h: usize, pb: usize, rot: Rotation) -> (Vec<u8>, usize, usize) {
    if rot == Rotation::None || w == 0 || h == 0 {
        return (src.to_vec(), w, h);
    }
    debug_assert_eq!(src.len(), w * h * pb, "输入长度与尺寸不符");

    let (nw, nh) = rot.oriented_size(w, h);
    let mut dst = vec![0u8; nw * nh * pb];
    let row_src = w * pb;

    match rot {
        Rotation::None => unreachable!(),
        // 顺时针 90°：dst(x', y') = src(x = y', y = h-1-x')
        Rotation::Cw90 => {
            for xp in 0..nw {
                for yp in 0..nh {
                    let sx = yp;
                    let sy = h - 1 - xp;
                    let si = sy * row_src + sx * pb;
                    let di = (yp * nw + xp) * pb;
                    dst[di..di + pb].copy_from_slice(&src[si..si + pb]);
                }
            }
        }
        // 逆时针 90°：dst(x', y') = src(x = w-1-y', y = x')
        Rotation::Ccw90 => {
            for xp in 0..nw {
                for yp in 0..nh {
                    let sx = w - 1 - yp;
                    let sy = xp;
                    let si = sy * row_src + sx * pb;
                    let di = (yp * nw + xp) * pb;
                    dst[di..di + pb].copy_from_slice(&src[si..si + pb]);
                }
            }
        }
        // 180°：dst(x, y) = src(w-1-x, h-1-y)
        Rotation::R180 => {
            for y in 0..nh {
                for x in 0..nw {
                    let sx = nw - 1 - x;
                    let sy = nh - 1 - y;
                    let si = sy * row_src + sx * pb;
                    let di = (y * nw + x) * pb;
                    dst[di..di + pb].copy_from_slice(&src[si..si + pb]);
                }
            }
        }
    }
    (dst, nw, nh)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2×3 灰度图，值＝行号*10+列号：
    /// ```text
    /// 0  1
    /// 10 11
    /// 20 21
    /// ```
    fn sample() -> (Vec<u8>, usize, usize) {
        (vec![0, 1, 10, 11, 20, 21], 2, 3)
    }

    #[test]
    fn cw90_turns_portrait_landscape() {
        let (s, w, h) = sample();
        let (d, nw, nh) = rotate(&s, w, h, 1, Rotation::Cw90);
        assert_eq!((nw, nh), (3, 2));
        // 顺时针后第一行应为 20 10 0
        assert_eq!(d, vec![20, 10, 0, 21, 11, 1]);
    }

    #[test]
    fn ccw90_is_inverse_of_cw90() {
        let (s, w, h) = sample();
        let (cw, cw_w, cw_h) = rotate(&s, w, h, 1, Rotation::Cw90);
        let (back, bw, bh) = rotate(&cw, cw_w, cw_h, 1, Rotation::Ccw90);
        assert_eq!((bw, bh), (w, h));
        assert_eq!(back, s, "逆时针必须能还原");
    }

    #[test]
    fn r180_twice_is_identity() {
        let (s, w, h) = sample();
        let (a, aw, ah) = rotate(&s, w, h, 1, Rotation::R180);
        assert_eq!(a, vec![21, 20, 11, 10, 1, 0]);
        let (b, _, _) = rotate(&a, aw, ah, 1, Rotation::R180);
        assert_eq!(b, s);
    }

    #[test]
    fn bgr_pixels_stay_intact() {
        // 1×2 的 BGR：红(0,0,255)、绿(0,255,0)
        let s = vec![0u8, 0, 255, 0, 255, 0];
        let (d, nw, nh) = rotate(&s, 1, 2, 3, Rotation::Cw90);
        assert_eq!((nw, nh), (2, 1));
        // 顺时针后横向排列：下面的像素到左边，上面的到右边（通道序不得错位）
        assert_eq!(d, vec![0, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn none_is_identity_copy() {
        let (s, w, h) = sample();
        let (d, nw, nh) = rotate(&s, w, h, 1, Rotation::None);
        assert_eq!((nw, nh), (w, h));
        assert_eq!(d, s);
    }
}
