//! `ExtendScript` の `ExternalObject` として読み込まれる DLL の入口。
//!
//! ```js
//! var lib = new ExternalObject("lib:" + dllPath);
//! lib.grid("120,4,0")  // 描画を始める / 設定を変える (BPM, 1小節の拍数, 1拍目の秒)
//! lib.grid("off")      // 止める
//! lib.grid("diag")     // 内部関数の解決結果
//! lib.grid("viewport") // タイムラインの描画範囲 (デバッグ用)
//! lib.grid("windows")  // 候補のパネルウィンドウ (デバッグ用)
//! lib.grid("status")   // 状態と処理時間
//! ```
//!
//! モジュールの分け方:
//! - 純粋な計算 (unsafe なし): [`grid`] 線の位置と描き分け、[`slot`] 機械語の探索、[`geom`] 矩形、[`stats`] 処理時間の集計
//! - AE の内部関数: [`ae`] (unsafe はここに閉じ、外には Result を返す)
//! - Win32 の資源を RAII で包む: [`win`]
//! - 状態と毎フレームの処理: [`overlay`]
//! - コマンドの解釈と応答: [`command`]

mod ae;
mod command;
mod geom;
mod grid;
mod num;
mod overlay;
mod probe;
mod slot;
mod stats;
mod win;

use std::ffi::{CStr, CString, c_char, c_long, c_void};

/// `ExtendScript` の値。`ty` が 4 なら文字列。
#[repr(C)]
pub struct TaggedData {
    data: TaggedValue,
    ty: i32,
    filler: i32,
}

#[repr(C)]
union TaggedValue {
    intval: c_long,
    fltval: f64,
    string: *mut c_char,
    hobject: *mut c_void,
}

const K_TYPE_STRING: i32 = 4;
const _: () = assert!(size_of::<TaggedData>() == 16);

impl TaggedData {
    /// 文字列なら、その中身
    ///
    /// # Safety
    /// 文字列型なら data.string は NUL 終端の文字列か null
    unsafe fn as_str(&self) -> Option<String> {
        if self.ty != K_TYPE_STRING {
            return None;
        }
        // SAFETY: ty が文字列なので、共用体の string が有効なメンバー
        let p = unsafe { self.data.string };
        if p.is_null() {
            return None;
        }
        // SAFETY: 呼び出し側の約束により、p は NUL 終端の文字列
        let s = unsafe { CStr::from_ptr(p) };
        Some(s.to_string_lossy().into_owned())
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ESInitialize(_argv: *const TaggedData, _argc: c_long) -> *const c_char {
    // 公開する関数とその引数の型 (s = 文字列)
    c"grid_s".as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn ESGetVersion() -> c_long {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn ESTerminate() {
    let _ = std::panic::catch_unwind(|| {
        probe::off();
        overlay::stop();
    });
}

/// `grid()` が返した文字列を解放する
///
/// # Safety
/// `p` は `grid()` が返した文字列か null であること (`ExtendScript` がそう呼ぶ)。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ESFreeMem(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: 呼び出し側の約束により、p は grid() で CString::into_raw したもの
        drop(unsafe { CString::from_raw(p.cast()) });
    }
}

/// `ExtendScript` から呼ばれる本体。
///
/// # Safety
/// `args` は `count` 個の `TaggedData`、`result` は書き込める `TaggedData` を指すこと (`ExtendScript` がそう呼ぶ)。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn grid(args: *const TaggedData, count: c_long, result: *mut TaggedData) -> c_long {
    // SAFETY: 呼び出し側の約束により、result は書き込める TaggedData か null
    let Some(result) = (unsafe { result.as_mut() }) else { return 0 };
    let first = if count >= 1 {
        // SAFETY: count >= 1 なので、args は少なくとも 1 個の TaggedData を指す (null なら None)
        unsafe { args.as_ref() }
    } else {
        None
    };
    // SAFETY: ExtendScript が渡す文字列型の値は NUL 終端
    let cmd = first.and_then(|a| unsafe { a.as_str() });
    let reply = std::panic::catch_unwind(|| command::run(cmd.as_deref().unwrap_or("")))
        .unwrap_or_else(|_| "panic".into());
    // NUL を取り除いたので CString::new は失敗しない
    let reply = CString::new(reply.replace('\0', "")).unwrap_or_default();
    result.data.string = reply.into_raw();
    result.ty = K_TYPE_STRING;
    0
}
