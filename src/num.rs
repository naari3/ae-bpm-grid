//! 浮動小数から整数への、範囲を確かめてからの変換。
//!
//! `as` での変換は範囲外を黙って飽和させるので、この DLL では使わずにここを通す。

/// 有限で i64 に収まるなら、0 方向に切り捨てて i64 に
#[allow(clippy::cast_possible_truncation)] // 範囲を確かめてから変換している
pub fn f64_to_i64(x: f64) -> Option<i64> {
    (x.is_finite() && x >= i64::MIN as f64 && x < i64::MAX as f64).then_some(x as i64)
}

/// 有限で usize に収まる 0 以上の値なら、0 方向に切り捨てて usize に
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 範囲を確かめてから変換している
pub fn f64_to_usize(x: f64) -> Option<usize> {
    (x.is_finite() && x >= 0.0 && x < usize::MAX as f64).then_some(x as usize)
}

/// 四捨五入して i32 に (画面の座標用)。範囲外なら None
#[allow(clippy::cast_possible_truncation)] // 範囲を確かめてから変換している
pub fn round_to_i32(x: f32) -> Option<i32> {
    let r = x.round();
    (r.is_finite() && r >= i32::MIN as f32 && r <= i32::MAX as f32).then_some(r as i32)
}

/// 0 以上の ms を、タイマーに渡す u32 に (切り上げ、上限で止める)
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamp で範囲を収めてから変換している
pub fn ms_to_u32(ms: f64) -> u32 {
    if ms.is_nan() { 1 } else { ms.ceil().clamp(1.0, f64::from(u32::MAX)) as u32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions() {
        assert_eq!(f64_to_i64(-1.9), Some(-1));
        assert_eq!(f64_to_i64(f64::NAN), None);
        assert_eq!(f64_to_i64(1e300), None);
        assert_eq!(f64_to_usize(3.7), Some(3));
        assert_eq!(f64_to_usize(-0.5), None);
        assert_eq!(round_to_i32(1262.5), Some(1263));
        assert_eq!(round_to_i32(-30801.0), Some(-30801));
        assert_eq!(round_to_i32(f32::INFINITY), None);
        assert_eq!(ms_to_u32(0.2), 1);
        assert_eq!(ms_to_u32(46.8), 47);
        assert_eq!(ms_to_u32(f64::NAN), 1);
    }
}
