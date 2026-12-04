//! 線の位置と描き分けの計算。Win32 にも AE にも依存しない。

use std::fmt;
use std::str::FromStr;

use crate::num::{f64_to_i64, f64_to_usize};

/// 線の間隔がこれより狭くなるときは間引く (px)
const MIN_SPACING_PX: f64 = 4.0;

/// 利用者が決める拍の並び
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub bpm: f64,
    /// 1 小節の拍数
    pub meter: u32,
    /// 1 拍目の時刻 (秒)
    pub offset: f64,
}

impl Default for Params {
    fn default() -> Self {
        Params { bpm: 120.0, meter: 4, offset: 0.0 }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParamsError {
    Format,
    Bpm,
    Meter,
    Offset,
}

impl fmt::Display for ParamsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ParamsError::Format => "expected \"bpm,meter,offset\"",
            ParamsError::Bpm => "bpm must be in 1..=999",
            ParamsError::Meter => "meter must be in 1..=32",
            ParamsError::Offset => "offset must be in -100000..=100000",
        })
    }
}

/// "120,4,0" の形 (BPM, 1 小節の拍数, 1 拍目の秒)
impl FromStr for Params {
    type Err = ParamsError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut it = s.split(',').map(str::trim);
        let (Some(bpm), Some(meter), Some(offset), None) = (it.next(), it.next(), it.next(), it.next()) else {
            return Err(ParamsError::Format);
        };
        let bpm: f64 = bpm.parse().map_err(|_| ParamsError::Format)?;
        let meter: u32 = meter.parse().map_err(|_| ParamsError::Format)?;
        let offset: f64 = offset.parse().map_err(|_| ParamsError::Format)?;
        if !(1.0..=999.0).contains(&bpm) {
            return Err(ParamsError::Bpm);
        }
        if !(1..=32).contains(&meter) {
            return Err(ParamsError::Meter);
        }
        if !(-100_000.0..=100_000.0).contains(&offset) {
            return Err(ParamsError::Offset);
        }
        Ok(Params { bpm, meter, offset })
    }
}

/// 線の種類
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// 小節頭
    Bar,
    /// 小節頭以外の拍
    Beat,
}

impl Line {
    /// 線の不透明度 (0〜255)
    pub const fn alpha(self) -> u8 {
        match self {
            Line::Bar => 0x1A,  // 約 10%
            Line::Beat => 0x0D, // 約 5%
        }
    }

    /// `UpdateLayeredWindow` に渡す画素 (premultiplied ARGB の白)
    pub const fn pixel(self) -> u32 {
        let a = self.alpha() as u32;
        (a << 24) | (a << 16) | (a << 8) | a
    }
}

/// 時刻 `[t_start, t_end]` を `width` px に描くときの、各列の線
pub fn columns(width: usize, t_start: f64, t_end: f64, p: &Params) -> Vec<Option<Line>> {
    let mut cols = vec![None; width];
    let span = t_end - t_start;
    // NaN は is_finite で弾く
    if width == 0 || !span.is_finite() || span <= 0.0 {
        return cols;
    }
    let spb = 60.0 / p.bpm;
    let px_per_sec = width as f64 / span;
    let px_per_beat = spb * px_per_sec;
    let meter = i64::from(p.meter);

    // 間隔が MIN_SPACING_PX 未満なら、小節単位から 2 倍ずつ間引く
    let mut step: i64 = if px_per_beat >= MIN_SPACING_PX { 1 } else { meter };
    while (step as f64) * px_per_beat < MIN_SPACING_PX {
        step *= 2;
    }

    let Some(first) = f64_to_i64(((t_start - p.offset) / (step as f64 * spb)).floor()).map(|k| k * step) else {
        return cols;
    };
    let x_of = |k: i64| (k as f64 * spb + p.offset - t_start) * px_per_sec;
    let beats = (0..).map(|i| first + i * step).take_while(|&k| x_of(k) < width as f64 - 0.5);
    for k in beats {
        if let Some(col) = f64_to_usize((x_of(k) + 0.5).floor()).and_then(|x| cols.get_mut(x)) {
            *col = Some(if k.rem_euclid(meter) == 0 { Line::Bar } else { Line::Beat });
        }
    }
    cols
}

#[inline]
fn rgb(c: u32) -> u32 {
    c & 0xFF_FFFF
}

/// 無彩色 (R = G = B) なら、その明るさ
#[inline]
fn gray(c: u32) -> Option<u8> {
    let [b, g, r, _] = c.to_le_bytes();
    (r == g && g == b).then_some(b)
}

/// 背景 `bg` に線を重ねたときの明るさ (`UpdateLayeredWindow` の合成結果)
#[inline]
pub fn blend(bg: u8, line: Line) -> u8 {
    let (bg, a) = (u32::from(bg), u32::from(line.alpha()));
    // bg と a がどちらも 255 以下なので、結果も 255 以下に収まる
    u8::try_from(a + (bg * (255 - a) + 127) / 255).unwrap_or(u8::MAX)
}

/// 行の背景色: 無彩色の中で最も多い色。3 px 未満しかなければ None。
pub fn background(row: &[u32]) -> Option<u8> {
    let mut hist = [0u32; 256];
    for v in row.iter().filter_map(|&c| gray(c)) {
        if let Some(h) = hist.get_mut(usize::from(v)) {
            *h += 1;
        }
    }
    // 同数なら暗い方
    let (v, &n) = hist.iter().enumerate().max_by_key(|&(v, n)| (*n, std::cmp::Reverse(v)))?;
    if n < 3 {
        return None;
    }
    u8::try_from(v).ok()
}

/// 取り込んだパネルの 1 行 (`row`) のうち、`left` から `out.len()` px を描画範囲として、
/// 背景の画素にだけ線を置く。戻り値は out が変わったか。
///
/// 線を置くのは、その画素と左右の画素が背景色のとき。
/// 前のフレームで描いた線が取り込みに写り込んでいても、その画素は背景とみなす。
pub fn paint_row(row: &[u32], left: usize, cols: &[Option<Line>], out: &mut [u32]) -> bool {
    let bg = row.get(left..left + out.len()).and_then(background);
    let mut changed = false;
    for (x, (col, px)) in cols.iter().zip(out.iter_mut()).enumerate() {
        let cx = left + x;
        let want = match (col, bg) {
            (Some(line), Some(bg)) if cx > 0 => {
                let bg_rgb = u32::from(bg) * 0x01_0101;
                let is_bg = |i: usize| row.get(i).is_some_and(|&c| rgb(c) == bg_rgb);
                let center_ok = is_bg(cx)
                    || row.get(cx).and_then(|&c| gray(c)).is_some_and(|v| v.abs_diff(blend(bg, *line)) <= 1);
                if center_ok && is_bg(cx - 1) && is_bg(cx + 1) { line.pixel() } else { 0 }
            }
            _ => 0,
        };
        if *px != want {
            *px = want;
            changed = true;
        }
    }
    changed
}

/// 描画範囲外の行を消す。戻り値は out が変わったか。
pub fn clear_row(out: &mut [u32]) -> bool {
    let changed = out.iter().any(|&p| p != 0);
    out.fill(0);
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(cols: &[Option<Line>]) -> Vec<(usize, Line)> {
        cols.iter().enumerate().filter_map(|(x, l)| l.map(|l| (x, l))).collect()
    }

    #[test]
    fn params_parse() {
        assert_eq!("120,4,0".parse(), Ok(Params { bpm: 120.0, meter: 4, offset: 0.0 }));
        assert_eq!(" 128.5 , 3 , -0.25 ".parse(), Ok(Params { bpm: 128.5, meter: 3, offset: -0.25 }));
        assert_eq!("0,4,0".parse::<Params>(), Err(ParamsError::Bpm));
        assert_eq!("120,33,0".parse::<Params>(), Err(ParamsError::Meter));
        assert_eq!("120,4,1e9".parse::<Params>(), Err(ParamsError::Offset));
        assert_eq!("120,4".parse::<Params>(), Err(ParamsError::Format));
        assert_eq!("120,4,0,1".parse::<Params>(), Err(ParamsError::Format));
        assert_eq!("abc".parse::<Params>(), Err(ParamsError::Format));
    }

    #[test]
    fn columns_at_120bpm() {
        // 960px で 20 秒: 0.5 秒 = 24px。4 拍ごとに小節頭。
        let cols = columns(960, 0.0, 20.0, &Params::default());
        let got: Vec<_> = lines(&cols).into_iter().take(6).collect();
        let (bar, beat) = (Line::Bar, Line::Beat);
        assert_eq!(got, vec![(0, bar), (24, beat), (48, beat), (72, beat), (96, bar), (120, beat)]);
    }

    #[test]
    fn columns_with_offset_and_meter() {
        // 24.5 で実測: 1466px で 20 秒、90 BPM、3 拍子、1 拍目 0.5 秒
        let cols = columns(1466, 0.0, 20.0, &Params { bpm: 90.0, meter: 3, offset: 0.5 });
        let got: Vec<_> = lines(&cols).into_iter().take(4).collect();
        let (bar, beat) = (Line::Bar, Line::Beat);
        assert_eq!(got, vec![(37, bar), (86, beat), (134, beat), (183, bar)]);
    }

    #[test]
    fn columns_after_scroll() {
        // 25.3 で実測: 表示 4.868923〜9.868923 秒を 960px に描くと、6 秒の小節頭は 217px
        let cols = columns(960, 4.868_923, 9.868_923, &Params::default());
        assert_eq!(cols[217], Some(Line::Bar));
    }

    #[test]
    fn columns_thin_out_when_dense() {
        // 100px で 100 秒: 1 拍 0.5px なので、間隔が 4px 以上になるまで小節頭から間引く
        let xs: Vec<_> = lines(&columns(100, 0.0, 100.0, &Params::default()));
        assert!(!xs.is_empty());
        assert!(xs.windows(2).all(|w| w[1].0 - w[0].0 >= 4), "{xs:?}");
        assert!(xs.iter().all(|(_, l)| *l == Line::Bar));
    }

    #[test]
    fn columns_degenerate_span() {
        assert!(columns(100, 5.0, 5.0, &Params::default()).iter().all(Option::is_none));
        assert!(columns(100, 0.0, f64::NAN, &Params::default()).iter().all(Option::is_none));
        assert!(columns(0, 0.0, 1.0, &Params::default()).is_empty());
    }

    #[test]
    fn blend_matches_observed() {
        // 25.3 の画面で実測: 背景 38 に小節頭 60、拍 49
        assert_eq!(blend(38, Line::Bar), 60);
        assert_eq!(blend(38, Line::Beat), 49);
    }

    const BG: u32 = 0xFF26_2626; // 38
    const BAR: u32 = 0xFF9E_4747; // レイヤーバー (赤系)

    #[test]
    fn background_picks_most_common_gray() {
        assert_eq!(background(&[BG, BG, BG, BAR, BAR, BAR, BAR]), Some(38));
        assert_eq!(background(&[BAR; 10]), None);
        assert_eq!(background(&[BG, BG, BAR]), None);
    }

    #[test]
    fn paint_only_on_background() {
        // 背景 6px、続いてバー 6px。列 2 と 8 に線。
        let mut row = vec![BG; 6];
        row.extend([BAR; 6]);
        let mut cols = vec![None; 12];
        cols[2] = Some(Line::Bar);
        cols[8] = Some(Line::Beat);
        let mut out = vec![0; 12];
        assert!(paint_row(&row, 0, &cols, &mut out));
        assert_eq!(out[2], Line::Bar.pixel());
        assert_eq!(out[8], 0);
        // 同じ入力なら変化なし
        assert!(!paint_row(&row, 0, &cols, &mut out));
    }

    #[test]
    fn paint_accepts_own_line_in_capture() {
        // 前のフレームの線が写り込んだ画素 (60) も背景とみなして描き続ける
        let mut row = vec![BG; 8];
        let drawn = (u32::from(blend(38, Line::Bar)) * 0x01_0101) | 0xFF00_0000;
        row[4] = drawn;
        let mut cols = vec![None; 8];
        cols[4] = Some(Line::Bar);
        let mut out = vec![0; 8];
        paint_row(&row, 0, &cols, &mut out);
        assert_eq!(out[4], Line::Bar.pixel());
    }

    #[test]
    fn paint_respects_left_offset_and_edges() {
        // 描画範囲は行の 2 px 目から 4 px。範囲の外の画素も左右の判定に使う。
        let row = vec![BG; 8];
        let cols = vec![Some(Line::Beat); 4];
        let mut out = vec![0; 4];
        paint_row(&row, 2, &cols, &mut out);
        assert!(out.iter().all(|&p| p == Line::Beat.pixel()));
        // 行の左端 (cx = 0) には描かない
        let mut out = vec![0; 4];
        paint_row(&row, 0, &cols, &mut out);
        assert_eq!(out[0], 0);
    }
}
