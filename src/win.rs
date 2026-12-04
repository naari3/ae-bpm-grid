//! Win32 の資源を RAII で包む薄い層。
//!
//! `unsafe` は 1 ブロック 1 操作にし、それぞれに SAFETY の説明を付ける。

use std::ffi::c_void;
use std::ptr::{from_mut, null, null_mut};

use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BitBlt, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ,
    MapWindowPoints, RGBQUAD, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject,
};
use windows_sys::Win32::Storage::Xps::{PW_CLIENTONLY, PrintWindow};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Shell::{RemoveWindowSubclass, SUBCLASSPROC, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, EnumChildWindows, EnumThreadWindows, GA_ROOT, GetAncestor, GetClassNameW,
    GetClientRect, GetWindowTextW, HWND_TOP, IsIconic, IsWindow, IsWindowVisible, KillTimer, RegisterClassW, SW_HIDE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer, SetWindowPos, ShowWindow, ULW_ALPHA, UnregisterClassW,
    UpdateLayeredWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW, WNDPROC,
};

use crate::geom::Rect;

/// この DLL のモジュールハンドル
pub fn this_module() -> HMODULE {
    let mut m = null_mut();
    let addr = (this_module as *const ()).cast::<u16>();
    // SAFETY: この DLL の中のアドレスから、含むモジュールを引くだけ (参照カウントは増やさない)
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            addr,
            &raw mut m,
        )
    };
    m
}

/// 単調増加の時刻 (ms)
pub fn now_ms() -> f64 {
    let (mut freq, mut count) = (0i64, 0i64);
    // SAFETY: 書き込み先は自分の変数
    unsafe { QueryPerformanceFrequency(&raw mut freq) };
    // SAFETY: 同上
    unsafe { QueryPerformanceCounter(&raw mut count) };
    if freq == 0 { 0.0 } else { count as f64 * 1000.0 / freq as f64 }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

const fn to_rect(r: RECT) -> Rect {
    Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

const EMPTY_RECT: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };

// ------------------------------------------------------------ DIB

/// 32bpp トップダウンの DIB。作った DC に選択したまま持つ。
pub struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    px: *mut u32,
    width: i32,
    height: i32,
    /// 1 行の画素数と、全体の画素数
    stride: usize,
    len: usize,
}

impl Dib {
    pub fn new(width: i32, height: i32) -> Option<Self> {
        let stride = usize::try_from(width).ok().filter(|&w| w > 0)?;
        let len = stride.checked_mul(usize::try_from(height).ok().filter(|&h| h > 0)?)?;
        // SAFETY: null を渡すと、画面と互換のメモリ DC を作る。解放は Drop で
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        if dc.is_null() {
            return None;
        }
        // ここから先で失敗しても、Drop が作れた分だけを解放する
        let mut dib = Self { dc, bmp: null_mut(), old: null_mut(), px: null_mut(), width, height, stride, len };
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).ok()?,
                biWidth: width,
                biHeight: -height, // 負ならトップダウン
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            bmiColors: [RGBQUAD::default()],
        };
        let mut bits: *mut c_void = null_mut();
        // SAFETY: bi は有効な BITMAPINFO、bits は書き込み先。解放は Drop で
        dib.bmp = unsafe { CreateDIBSection(dc, &raw const bi, DIB_RGB_COLORS, &raw mut bits, null_mut(), 0) };
        if dib.bmp.is_null() || bits.is_null() {
            return None;
        }
        // SAFETY: dc も bmp も上で作ったもの。元の選択は old に取っておき、Drop で戻す
        dib.old = unsafe { SelectObject(dc, dib.bmp) };
        dib.px = bits.cast();
        Some(dib)
    }

    /// 大きさが違うときだけ作り直す
    pub fn ensure(slot: &mut Option<Self>, width: i32, height: i32) -> Option<&mut Self> {
        if slot.as_ref().is_none_or(|d| d.width != width || d.height != height) {
            *slot = Self::new(width, height);
        }
        slot.as_mut()
    }

    pub const fn width(&self) -> i32 {
        self.width
    }

    pub const fn height(&self) -> i32 {
        self.height
    }

    pub const fn dc(&self) -> HDC {
        self.dc
    }

    pub const fn pixels(&self) -> &[u32] {
        // SAFETY: px は CreateDIBSection が返した len 個の u32 で、Dib が生きている間有効
        unsafe { std::slice::from_raw_parts(self.px, self.len) }
    }

    pub const fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: 同上。&mut self なので他に借用はない
        unsafe { std::slice::from_raw_parts_mut(self.px, self.len) }
    }

    /// y 行目 (範囲外なら None)
    pub fn row(&self, y: i32) -> Option<&[u32]> {
        let start = usize::try_from(y).ok()?.checked_mul(self.stride)?;
        self.pixels().get(start..start.checked_add(self.stride)?)
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        if !self.old.is_null() {
            // SAFETY: new で選択を差し替えた DC に、元のオブジェクトを戻す
            unsafe { SelectObject(self.dc, self.old) };
        }
        if !self.bmp.is_null() {
            // SAFETY: new で作ったビットマップ。上で DC から外してある
            unsafe { DeleteObject(self.bmp) };
        }
        // SAFETY: new で作った DC (dc が null の Dib は作らない)
        unsafe { DeleteDC(self.dc) };
    }
}

// ------------------------------------------------------------ ウィンドウ

/// 登録したウィンドウクラス。Drop で登録を外す。
pub struct WindowClass {
    name: Vec<u16>,
}

impl WindowClass {
    pub fn register(name: &str, proc: WNDPROC) -> Option<Self> {
        let name = wide(name);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: proc,
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: this_module(),
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: name.as_ptr(),
        };
        // SAFETY: wc は有効。クラス名の文字列は、登録の間ずっと self.name が持つ
        let atom = unsafe { RegisterClassW(&raw const wc) };
        (atom != 0).then_some(Self { name })
    }

    pub fn create(&self, ex_style: WINDOW_EX_STYLE, style: WINDOW_STYLE, parent: HWND) -> Option<Window> {
        let title = [0u16];
        // SAFETY: クラスは登録済み。親は呼び出し側が渡した有効なウィンドウか HWND_MESSAGE
        let h = unsafe {
            CreateWindowExW(
                ex_style,
                self.name.as_ptr(),
                title.as_ptr(),
                style,
                0,
                0,
                0,
                0,
                parent,
                null_mut(),
                this_module(),
                null(),
            )
        };
        (!h.is_null()).then_some(Window(h))
    }
}

impl Drop for WindowClass {
    fn drop(&mut self) {
        // SAFETY: register で登録したクラス。ウィンドウは先に壊れている (Running のフィールド順)
        unsafe { UnregisterClassW(self.name.as_ptr(), this_module()) };
    }
}

/// 自分で作ったウィンドウ。Drop で壊す (親と一緒に既に壊れていれば何もしない)。
pub struct Window(HWND);

impl Window {
    pub const fn hwnd(&self) -> HWND {
        self.0
    }

    pub fn set_timer(&self, id: usize, ms: u32) -> bool {
        // SAFETY: 自分のウィンドウ。タイマーはウィンドウと一緒に消える
        unsafe { SetTimer(self.0, id, ms, None) != 0 }
    }

    pub fn kill_timer(&self, id: usize) {
        // SAFETY: 自分のウィンドウ。無いタイマーなら失敗するだけ
        unsafe { KillTimer(self.0, id) };
    }

    pub fn is_visible(&self) -> bool {
        // SAFETY: 状態を読むだけ
        unsafe { IsWindowVisible(self.0) != 0 }
    }

    pub fn hide(&self) {
        if self.is_visible() {
            // SAFETY: 自分のウィンドウを隠すだけ
            unsafe { ShowWindow(self.0, SW_HIDE) };
        }
    }

    /// 親のクライアント座標で rect に置き、表示する
    pub fn place(&self, rect: Rect) {
        // SAFETY: 自分のウィンドウを動かすだけ (フォーカスは取らない)
        unsafe {
            SetWindowPos(
                self.0,
                HWND_TOP,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        };
    }

    /// layered window の中身を dib で置き換える
    pub fn update_layered(&self, dib: &Dib) -> bool {
        let size = SIZE { cx: dib.width(), cy: dib.height() };
        let zero = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: u8::try_from(AC_SRC_OVER).unwrap_or_default(),
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: u8::try_from(AC_SRC_ALPHA).unwrap_or_default(),
        };
        // SAFETY: dib の DC と大きさをそのまま渡す。他の引数は自分の変数
        unsafe {
            UpdateLayeredWindow(
                self.0,
                null_mut(),
                null(),
                &raw const size,
                dib.dc(),
                &raw const zero,
                0,
                &raw const blend,
                ULW_ALPHA,
            ) != 0
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: 状態を読むだけ
        if unsafe { IsWindow(self.0) } != 0 {
            // SAFETY: 自分で作ったウィンドウ。この UI スレッドで壊す
            unsafe { DestroyWindow(self.0) };
        }
    }
}

// ------------------------------------------------------------ サブクラス

/// よそのウィンドウに付けたサブクラス。Drop で外す。
///
/// 付けたまま DLL が外れると、AE が解放済みのコードを呼んで落ちる。
/// 必ずこの値を DLL より先に捨てること (Running が持ち、stop と `ESTerminate` で捨てる)。
pub struct Subclass {
    hwnd: HWND,
    proc: SUBCLASSPROC,
    id: usize,
}

impl Subclass {
    pub fn attach(target: Foreign, proc: SUBCLASSPROC, id: usize, data: usize) -> Option<Self> {
        // SAFETY: target はこの UI スレッドのウィンドウ (SetWindowSubclass は同じスレッドからしか付けられない)
        let ok = unsafe { SetWindowSubclass(target.0, proc, id, data) } != 0;
        ok.then_some(Self { hwnd: target.0, proc, id })
    }
}

impl Drop for Subclass {
    fn drop(&mut self) {
        // SAFETY: attach で付けたもの。ウィンドウが既に無ければ失敗するだけ
        unsafe { RemoveWindowSubclass(self.hwnd, self.proc, self.id) };
    }
}

// ------------------------------------------------------------ よそのウィンドウ (AE のパネル)

/// AE のウィンドウ。持ち主ではないので壊さない。
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Foreign(pub HWND);

impl Foreign {
    pub fn is_alive_and_visible(self) -> bool {
        // SAFETY: 状態を読むだけ (無効なハンドルなら 0 が返る)
        let alive = unsafe { IsWindow(self.0) } != 0;
        // SAFETY: 同上
        alive && unsafe { IsWindowVisible(self.0) } != 0
    }

    /// 最上位のウィンドウが最小化されているか
    pub fn root_is_minimized(self) -> bool {
        // SAFETY: 状態を読むだけ
        let root = unsafe { GetAncestor(self.0, GA_ROOT) };
        // SAFETY: 同上
        unsafe { IsIconic(root) != 0 }
    }

    fn client_rect(self) -> RECT {
        let mut r = EMPTY_RECT;
        // SAFETY: 書き込み先は自分の変数
        unsafe { GetClientRect(self.0, &raw mut r) };
        r
    }

    pub fn client_size(self) -> (i32, i32) {
        let r = self.client_rect();
        (r.right, r.bottom)
    }

    pub fn client_on_screen(self) -> Rect {
        let mut r = self.client_rect();
        // SAFETY: RECT は POINT 2 つと同じ並び。書き込み先は自分の変数
        unsafe { MapWindowPoints(self.0, null_mut(), from_mut(&mut r).cast::<POINT>(), 2) };
        to_rect(r)
    }

    /// スクリーン座標の矩形を、このウィンドウのクライアント座標に
    pub fn screen_to_client(self, r: Rect) -> Rect {
        let mut p = POINT { x: r.left, y: r.top };
        // SAFETY: 書き込み先は自分の変数
        unsafe { ScreenToClient(self.0, &raw mut p) };
        r.offset(p.x - r.left, p.y - r.top)
    }

    fn class_and_title(self) -> Option<(String, String)> {
        let mut class = [0u16; 64];
        let mut title = [0u16; 64];
        // SAFETY: バッファの長さを渡している
        let class_len = unsafe { GetClassNameW(self.0, class.as_mut_ptr(), 64) };
        // SAFETY: 同上
        let title_len = unsafe { GetWindowTextW(self.0, title.as_mut_ptr(), 64) };
        let text = |b: &[u16], n: i32| b.get(..usize::try_from(n).ok()?).map(String::from_utf16_lossy);
        Some((text(&class, class_len)?, text(&title, title_len)?))
    }

    /// クライアント領域を dib に写す
    pub fn capture_into(self, dib: &Dib, mode: Capture) -> bool {
        match mode {
            Capture::WindowDc => {
                // SAFETY: このウィンドウの DC を借りる。下で必ず返す
                let dc = unsafe { GetDC(self.0) };
                if dc.is_null() {
                    return false;
                }
                // SAFETY: dib の DC と大きさ、借りた DC をそのまま渡す
                let ok = unsafe { BitBlt(dib.dc(), 0, 0, dib.width(), dib.height(), dc, 0, 0, SRCCOPY) } != 0;
                // SAFETY: 上で借りた DC を返す
                unsafe { ReleaseDC(self.0, dc) };
                // SAFETY: GDI の未処理の描画を流すだけ
                unsafe { GdiFlush() };
                ok
            }
            // SAFETY: dib の DC にウィンドウを描かせる
            Capture::Print => unsafe { PrintWindow(self.0, dib.dc(), PW_CLIENTONLY) != 0 },
        }
    }
}

/// パネルの見た目の取り込み方
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    /// ウィンドウ DC から `BitBlt` (約 2ms)
    WindowDc,
    /// `PrintWindow(PW_CLIENTONLY)` (約 15ms)。ウィンドウ DC から取れなかったときの代わり
    Print,
}

const PANEL_CLASS: &str = "DroverLord - Window Class";
const PANEL_TITLE: &str = "DroverLord - TabPanel Window";

type Panels = Vec<(Foreign, Rect)>;

unsafe extern "system" fn collect_panel(h: HWND, lp: LPARAM) -> i32 {
    // SAFETY: lp は panels() が渡した、列挙の間だけ生きている Vec を指す
    let out = unsafe { &mut *(lp as *mut Panels) };
    let w = Foreign(h);
    // SAFETY: 状態を読むだけ
    let visible = unsafe { IsWindowVisible(h) } != 0;
    if visible && w.class_and_title().is_some_and(|(c, t)| c == PANEL_CLASS && t == PANEL_TITLE) {
        out.push((w, w.client_on_screen()));
    }
    1
}

unsafe extern "system" fn collect_from_top(h: HWND, lp: LPARAM) -> i32 {
    // SAFETY: 状態を読むだけ
    if unsafe { IsWindowVisible(h) } != 0 {
        // SAFETY: lp は panels() からそのまま受け渡す
        unsafe { EnumChildWindows(h, Some(collect_panel), lp) };
    }
    1
}

/// この UI スレッドのウィンドウの中から、AE のタブパネルを全部集める
pub fn panels() -> Panels {
    let mut out = Panels::new();
    // SAFETY: 引数を取らない
    let thread = unsafe { GetCurrentThreadId() };
    // SAFETY: lp は列挙の間だけ生きている out を指し、コールバックは同じスレッドで同期的に呼ばれる
    unsafe { EnumThreadWindows(thread, Some(collect_from_top), from_mut(&mut out) as LPARAM) };
    out
}

/// target (スクリーン座標) を含む、最も小さいタブパネル
pub fn find_panel(target: &Rect) -> Option<Foreign> {
    panels().into_iter().filter(|(_, r)| r.contains(target)).min_by_key(|(_, r)| r.area()).map(|(w, _)| w)
}
