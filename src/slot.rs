//! 機械語から、列の矩形を返す仮想関数のスロットを探す。
//!
//! `CTLOutlinePano::TimeNeedle_Scrub` の冒頭で、列 0x13 を引数に `call [rax+disp32]` している。
//!
//! | 版   | 引数の積み方            | 呼び出し          |
//! |------|-------------------------|-------------------|
//! | 24.5 | `lea r8d,[rsi+0x13]`    | `call [rax+0x7B0]`|
//! | 25.3 | `mov r8d,0x13`          | `call [rax+0x738]`|
//! | 26.3 | `mov r8d,0x13`          | `call [rax+0x6F0]`|

/// 探す範囲 (関数の先頭からのバイト数)
pub const SCAN_LEN: usize = 0x200;
/// 引数を積んでから呼び出しまでの最大距離
const CALL_WINDOW: usize = 24;

/// r8d に 0x13 を入れる命令なら、その長さ
fn loads_column_id(code: &[u8]) -> Option<usize> {
    match code {
        // mov r8d, 0x13
        [0x41, 0xB8, 0x13, 0, 0, 0, ..] => Some(6),
        // lea r8d, [reg+0x13] (reg は直前で 0 にされている前提。SIB 形式は除く)
        [0x44, 0x8D, modrm, 0x13, ..] if modrm & 0xF8 == 0x40 && *modrm != 0x44 => Some(4),
        _ => None,
    }
}

/// `call qword ptr [reg+disp32]` (FF /2, mod=10) なら disp32
fn call_disp32(code: &[u8]) -> Option<i32> {
    match code {
        [0xFF, modrm, d0, d1, d2, d3, ..] if modrm & 0xF8 == 0x90 && modrm & 7 != 4 => {
            Some(i32::from_le_bytes([*d0, *d1, *d2, *d3]))
        }
        _ => None,
    }
}

/// スロットのバイトオフセット (vtable の先頭から)
pub fn find_column_rect_slot(code: &[u8]) -> Option<u32> {
    (0..code.len()).find_map(|i| {
        let after = i + loads_column_id(code.get(i..)?)?;
        (after..(after + CALL_WINDOW).min(code.len()))
            .filter_map(|j| call_disp32(code.get(j..)?))
            .find(|d| (0x100..0x4000).contains(d) && d % 8 == 0)
            .and_then(|d| u32::try_from(d).ok())
    })
}

#[cfg(test)]
mod tests {
    use super::find_column_rect_slot;

    #[test]
    fn mov_r8d_25_3() {
        // mov rax,[rcx]; mov r8d,0x13; lea rdx,[rsp+0x78]; call [rax+0x738]
        let code = [0x48, 0x8B, 0x01, 0x41, 0xB8, 0x13, 0, 0, 0, 0x48, 0x8D, 0x54, 0x24, 0x78, 0xFF, 0x90, 0x38, 0x07, 0, 0];
        assert_eq!(find_column_rect_slot(&code), Some(0x738));
    }

    #[test]
    fn lea_r8d_24_5() {
        // lea r8d,[rsi+0x13]; lea rdx,[rsp+0x78]; call [rax+0x7B0]
        let code = [0x44, 0x8D, 0x46, 0x13, 0x48, 0x8D, 0x54, 0x24, 0x78, 0xFF, 0x90, 0xB0, 0x07, 0, 0];
        assert_eq!(find_column_rect_slot(&code), Some(0x7B0));
    }

    #[test]
    fn ignores_unaligned_or_far_calls() {
        // disp が 8 の倍数でない / 呼び出しが遠すぎる
        let code = [0x41, 0xB8, 0x13, 0, 0, 0, 0xFF, 0x90, 0x34, 0x07, 0, 0];
        assert_eq!(find_column_rect_slot(&code), None);
        let mut far = vec![0x41, 0xB8, 0x13, 0, 0, 0];
        far.extend([0x90; 30]);
        far.extend([0xFF, 0x90, 0x38, 0x07, 0, 0]);
        assert_eq!(find_column_rect_slot(&far), None);
    }

    #[test]
    fn short_or_empty_input() {
        assert_eq!(find_column_rect_slot(&[]), None);
        assert_eq!(find_column_rect_slot(&[0x41, 0xB8, 0x13]), None);
        assert_eq!(find_column_rect_slot(&[0x41, 0xB8, 0x13, 0, 0, 0, 0xFF, 0x90]), None);
    }
}
