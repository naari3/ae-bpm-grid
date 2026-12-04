//! 実験用: タイムラインのパネルに届くウィンドウメッセージを数える。
//!
//! 「AE がパネルを描き直したとき」を掴めるかを確かめるためのもの。
//! パネルと、その親 (`OS_ViewContainer`) をサブクラス化し、メッセージの種類ごとの回数を数える。
//! DLL を外す前に必ず [`off`] でサブクラスを外す (`ESTerminate` と `"off"` から呼ぶ)。

use std::cell::RefCell;
use std::collections::BTreeMap;

use serde_json::{Value, json};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::GetParent;

const SUBCLASS_ID: usize = 0x4250_4D47; // "BPMG"

#[derive(Default)]
struct Probe {
    /// サブクラス化したウィンドウ (0: パネル, 1: 親)
    hooked: Vec<HWND>,
    /// (どのウィンドウか, メッセージ) → 回数
    counts: BTreeMap<(usize, u32), u64>,
    /// 記録を始めた時刻 (ms)
    origin: f64,
    /// パネルへの `WM_PAINT` などの時刻と、そのときの表示範囲
    events: Vec<Value>,
}

/// 時刻と表示範囲を記録するメッセージ
fn is_logged(msg: u32) -> bool {
    matches!(msg, 0x000F | 0x0201 | 0x0202 | 0x020A | 0x020E)
}

const MAX_EVENTS: usize = 2000;

use crate::win::now_ms;

thread_local! {
    static PROBE: RefCell<Probe> = RefCell::default();
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    which: usize,
) -> LRESULT {
    PROBE.with(|p| {
        if let Ok(mut p) = p.try_borrow_mut() {
            *p.counts.entry((which, msg)).or_default() += 1;
        }
    });
    // AE の描画を先に済ませる
    // SAFETY: サブクラスの中から、受け取った引数のまま次の処理に渡す
    let r = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    if which == 0 && is_logged(msg) {
        // 描き終わった直後の表示範囲 (読むだけ。SEH で包まれている)
        let vp = crate::ae::query_viewport().ok().map(|v| json!([v.t_start, v.t_end, v.rect.left, v.rect.right]));
        PROBE.with(|p| {
            if let Ok(mut p) = p.try_borrow_mut()
                && p.events.len() < MAX_EVENTS
            {
                let t = now_ms() - p.origin;
                p.events.push(json!({ "t": (t * 10.0).round() / 10.0, "msg": name(msg), "vp": vp }));
            }
        });
    }
    r
}

/// パネル (と親) のサブクラス化を始める。既に始めていれば何もしない。
pub fn on(panel: HWND) -> bool {
    PROBE.with(|p| {
        let mut p = p.borrow_mut();
        if !p.hooked.is_empty() {
            return true;
        }
        // SAFETY: panel はこの UI スレッドのウィンドウ。親を引くだけ
        let parent = unsafe { GetParent(panel) };
        for (which, h) in [panel, parent].into_iter().enumerate() {
            if h.is_null() {
                continue;
            }
            // SAFETY: h はこの UI スレッドのウィンドウ (同じスレッドからしか付けられない)。外すのは off で
            if unsafe { SetWindowSubclass(h, Some(subclass_proc), SUBCLASS_ID, which) } != 0 {
                p.hooked.push(h);
            }
        }
        !p.hooked.is_empty()
    })
}

/// サブクラスを外す
pub fn off() {
    PROBE.with(|p| {
        if let Ok(mut p) = p.try_borrow_mut() {
            for h in p.hooked.drain(..) {
                // SAFETY: on で付けたもの。ウィンドウが既に無ければ失敗するだけ
                unsafe { RemoveWindowSubclass(h, Some(subclass_proc), SUBCLASS_ID) };
            }
            p.counts.clear();
            p.events.clear();
        }
    });
}

pub fn reset() {
    PROBE.with(|p| {
        let mut p = p.borrow_mut();
        p.counts.clear();
        p.events.clear();
        p.origin = now_ms();
    });
}

fn name(msg: u32) -> String {
    match msg {
        0x000F => "WM_PAINT".into(),
        0x0014 => "WM_ERASEBKGND".into(),
        0x0085 => "WM_NCPAINT".into(),
        0x0005 => "WM_SIZE".into(),
        0x0003 => "WM_MOVE".into(),
        0x0046 => "WM_WINDOWPOSCHANGING".into(),
        0x0047 => "WM_WINDOWPOSCHANGED".into(),
        0x0084 => "WM_NCHITTEST".into(),
        0x0020 => "WM_SETCURSOR".into(),
        0x0200 => "WM_MOUSEMOVE".into(),
        0x0201 => "WM_LBUTTONDOWN".into(),
        0x0202 => "WM_LBUTTONUP".into(),
        0x020A => "WM_MOUSEWHEEL".into(),
        0x020E => "WM_MOUSEHWHEEL".into(),
        0x0113 => "WM_TIMER".into(),
        0x02A3 => "WM_MOUSELEAVE".into(),
        0x0318 => "WM_PRINTCLIENT".into(),
        0x0317 => "WM_PRINT".into(),
        m => format!("0x{m:04X}"),
    }
}

/// 今までの回数 (ウィンドウごと、メッセージ名ごと)
pub fn report() -> Value {
    PROBE.with(|p| {
        let p = p.borrow();
        let mut by: BTreeMap<&str, BTreeMap<String, u64>> = BTreeMap::new();
        for (&(which, msg), &n) in &p.counts {
            by.entry(if which == 0 { "panel" } else { "parent" }).or_default().insert(name(msg), n);
        }
        json!({ "hooked": p.hooked.len(), "counts": by, "events": p.events })
    })
}
