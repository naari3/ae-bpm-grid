//! タイムラインの上に重ねる透明ウィンドウの、状態と毎フレームの処理。
//!
//! すべて AE の UI スレッドで動く (ExtendScript の呼び出しも WM_TIMER も同じスレッド)。
//! 動いている間だけ存在する資源は [`Running`] にまとめ、止めるときはそれを捨てるだけにする。
//!
//! 描き直しのきっかけ:
//! - タイムラインのパネルに `WM_PAINT` が来たとき (AE が描き終えた直後)。
//!   ズーム、スクロール、レイヤーの編集、再生ヘッドの移動はすべてこれで拾える。
//!   パネルの移動や大きさの変更 (`WM_WINDOWPOSCHANGED` / `WM_SIZE`) も同じ扱い。
//! - 250ms ごとの見回り。パネルを見つける前と、`WM_PAINT` を伴わない変化への保険。
//!   表示範囲が前回と同じなら何もしない。

use std::cell::{Cell, RefCell};

use serde::Serialize;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::DefSubclassProc;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HTTRANSPARENT, HWND_MESSAGE, MA_NOACTIVATE, PostMessageW, WM_APP, WM_MOUSEACTIVATE,
    WM_NCHITTEST, WM_PAINT, WM_SIZE, WM_TIMER, WM_WINDOWPOSCHANGED, WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TRANSPARENT,
};

use crate::ae::{self, QueryError, Viewport};
use crate::geom::Rect;
use crate::grid::{self, Params};
use crate::stats::{FrameStats, StatsReport, Timing};
use crate::num::ms_to_u32;
use crate::win::{Capture, Dib, Foreign, Subclass, Window, WindowClass, now_ms};

/// 見回りのタイマー
const POLL_TIMER: usize = 1;
const POLL_MS: u32 = 250;
/// 間隔を空けている最中に来た描き直しを、空け終わったときに 1 回だけ行うタイマー
const DEFER_TIMER: usize = 2;
/// パネルの描き直しを、ホストウィンドウに知らせるメッセージ
const WM_REFRESH: u32 = WM_APP + 0x42;
/// パネルに付けるサブクラスの ID
const PANEL_SUBCLASS_ID: usize = 0x4250_4D48;
/// 描き終えてから次のフレームまで、最近の平均処理時間のこの倍だけ空ける (処理の割合を 1/4 以下に)
const IDLE_RATIO: f64 = 3.0;
/// 空ける時間の上限 (ms)。単発の重いフレームで長く止まらないように
const MAX_IDLE_MS: f64 = 50.0;
/// 処理時間の指数移動平均で、最新の値に掛ける重み
const AVG_WEIGHT: f64 = 0.2;

/// 処理時間の指数移動平均を更新する
fn update_avg(avg: Option<f64>, cost: f64) -> f64 {
    match avg {
        None => cost,
        Some(a) => a + (cost - a) * AVG_WEIGHT,
    }
}

/// 描き終えてから次のフレームまで空ける時間 (ms)
fn idle_after(avg_cost: f64) -> f64 {
    (avg_cost * IDLE_RATIO).clamp(0.0, MAX_IDLE_MS)
}

/// 利用者に返す状態
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    #[default]
    Off,
    /// 線を表示している
    Visible,
    /// タイムラインが見えていない (コンプがない、タブが隠れている など)
    NoView,
    /// AE が最小化されている
    Hidden,
    /// AE の内部関数で例外が出た
    Fault,
    PaintError,
    WindowError,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Off => "off",
            Status::Visible => "visible",
            Status::NoView => "no-view",
            Status::Hidden => "hidden",
            Status::Fault => "fault",
            Status::PaintError => "paint-error",
            Status::WindowError => "window-error",
        }
    }
}

/// 何がきっかけで描き直したかの回数
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Counts {
    /// パネルの描き直しの直後に、その場で
    pub inline: u64,
    /// パネルの描き直しの知らせを受けて (その場で描けなかったとき、パネルの移動や大きさの変更)
    pub paint: u64,
    /// 見回りで変化を見つけて
    pub poll: u64,
    /// 間隔を空け終わってから
    pub deferred: u64,
    /// 見回りで変化がなく、何もしなかった
    pub poll_skipped: u64,
    /// ウィンドウ DC から取り込めず、PrintWindow で取り込んだ
    pub capture_fallback: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Trigger {
    Start,
    Inline,
    Paint,
    Poll,
    Deferred,
}

/// 重ねているウィンドウと、その親のパネル。
/// フィールドは宣言順に drop される: サブクラス → ウィンドウ の順に外れる。
struct Overlay {
    _hook: Subclass,
    window: Window,
    panel: Foreign,
    /// 最後に置いた位置 (パネルのクライアント座標)
    placed: Option<Rect>,
}

thread_local! {
    /// 描き直しの知らせを積んだまま、まだ処理していないか (積みすぎないため)
    static REFRESH_PENDING: Cell<bool> = const { Cell::new(false) };
    /// まだ描き直しに反映していない、最初のパネルの描き直しの時刻 (遅れを測るため)
    static FIRST_PAINT_AT: Cell<Option<f64>> = const { Cell::new(None) };
    /// 知らせが届いたのに状態を借りられず (再入)、何もしなかった回数 (調査用)
    static BUSY_SKIPS: Cell<u64> = const { Cell::new(0) };
}

/// 遅れが大きかった回の記録 (調査用)
#[derive(Clone, Copy, Debug, Serialize)]
pub struct SlowFrame {
    /// 描画を始めてからの時刻 (ms)
    pub at: f64,
    pub trigger: Trigger,
    /// AE の描き直しから、こちらが描き終えるまで
    pub latency: f64,
    /// そのうち、知らせが処理され始めるまで待たされた時間
    pub queued: f64,
    /// そのうち、処理し始めてから描き終えるまで
    pub work: f64,
    /// 前のフレームを描き終えてから、この知らせの元になった AE の描き直しまで
    pub idle_before: f64,
    /// ここまでに再入で飛ばした回数 (累計)
    pub busy_skips: u64,
}

const SLOW_MS: f64 = 100.0;
const MAX_SLOW: usize = 50;

/// パネルのサブクラス。AE が描き終えた直後に、こちらも描き直す。
///
/// - `WM_PAINT`: その場で描き直す。AE がこの後しばらく忙しくなっても、線がタイムラインと同時に変わる。
///   状態を借りられない (再入) ときだけ、ホストへの知らせに回す。
/// - `WM_WINDOWPOSCHANGED` / `WM_SIZE`: AE の配置が途中かもしれないので、ホストへの知らせに回す。
///
/// data はホストウィンドウ。
unsafe extern "system" fn panel_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _id: usize, host: usize) -> LRESULT {
    // SAFETY: サブクラスの中から、受け取った引数のまま AE の処理に渡す
    let r = unsafe { DefSubclassProc(h, msg, w, l) };
    if matches!(msg, WM_PAINT | WM_WINDOWPOSCHANGED | WM_SIZE) {
        let now = now_ms();
        if FIRST_PAINT_AT.get().is_none() {
            FIRST_PAINT_AT.set(Some(now));
        }
        let drawn = msg == WM_PAINT
            && std::panic::catch_unwind(|| with_state(|s| s.refresh(Trigger::Inline, now))).ok().flatten().is_some();
        if !drawn && !REFRESH_PENDING.replace(true) {
            // SAFETY: host は attach のときに渡したホストウィンドウ。壊れていれば失敗するだけ
            unsafe { PostMessageW(host as HWND, WM_REFRESH, 0, 0) };
        }
    }
    r
}

/// 動いている間だけ存在する資源。フィールドは宣言順に drop される:
/// ウィンドウ → DIB → ウィンドウクラス の順に壊れるよう並べてある。
struct Running {
    overlay: Option<Overlay>,
    /// タイマーと描き直しの知らせを受けるだけのウィンドウ。持っている間タイマーが動く
    host: Window,
    capture: Option<Dib>,
    out: Option<Dib>,
    /// 次に描き直しを強制するか (設定が変わったとき)
    dirty: bool,
    /// この時刻 (ms) までは処理を飛ばす
    next_at: f64,
    /// 処理時間の指数移動平均 (ms)
    avg_cost: Option<f64>,
    /// 前回描いた表示範囲 (見回りで変化を見るため)
    last: Option<(Rect, f64, f64)>,
    /// 直前のフレームで、取り込みに代わりの経路 (PrintWindow) を使ったか
    used_fallback: bool,
    overlay_class: WindowClass,
    _host_class: WindowClass,
}

#[derive(Default)]
struct State {
    params: Params,
    status: Status,
    timing: Timing,
    counts: Counts,
    stats: FrameStats,
    /// 遅れが SLOW_MS を超えた回 (先頭から MAX_SLOW 件)
    slow: Vec<SlowFrame>,
    /// 描画を始めた時刻と、前のフレームを描き終えた時刻 (ms)
    started_at: f64,
    last_frame_end: f64,
    running: Option<Running>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// 状態を借りて f を呼ぶ。再入で借りられないときは None。
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

unsafe extern "system" fn host_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let trigger = match (msg, w) {
        (WM_REFRESH, _) => {
            REFRESH_PENDING.set(false);
            Trigger::Paint
        }
        (WM_TIMER, POLL_TIMER) => Trigger::Poll,
        (WM_TIMER, DEFER_TIMER) => Trigger::Deferred,
        // SAFETY: 自分のウィンドウプロシージャから、受け取った引数のまま既定の処理に渡す
        _ => return unsafe { DefWindowProcW(h, msg, w, l) },
    };
    let dispatched = now_ms();
    let done = std::panic::catch_unwind(|| with_state(|s| s.refresh(trigger, dispatched))).ok().flatten();
    if done.is_none() {
        BUSY_SKIPS.set(BUSY_SKIPS.get() + 1);
    }
    0
}

unsafe extern "system" fn overlay_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        // マウスは下の AE に通し、フォーカスも取らない
        WM_NCHITTEST => LRESULT::try_from(HTTRANSPARENT).unwrap_or_default(),
        WM_MOUSEACTIVATE => LRESULT::try_from(MA_NOACTIVATE).unwrap_or_default(),
        // SAFETY: 自分のウィンドウプロシージャから、受け取った引数のまま既定の処理に渡す
        _ => unsafe { DefWindowProcW(h, msg, w, l) },
    }
}

impl Running {
    fn start() -> Option<Running> {
        let host_class = WindowClass::register("AE.BPMGridRs.Host", Some(host_proc))?;
        let overlay_class = WindowClass::register("AE.BPMGridRs.Overlay", Some(overlay_proc))?;
        let host = host_class.create(0, 0, HWND_MESSAGE)?;
        host.set_timer(POLL_TIMER, POLL_MS).then_some(())?;
        // 前に動いていたときの知らせは、そのホストと一緒に消えている
        REFRESH_PENDING.set(false);
        FIRST_PAINT_AT.set(None);
        Some(Running {
            overlay: None,
            host,
            capture: None,
            out: None,
            dirty: true,
            next_at: 0.0,
            avg_cost: None,
            last: None,
            used_fallback: false,
            overlay_class,
            _host_class: host_class,
        })
    }

    fn hide(&self) {
        if let Some(o) = &self.overlay {
            o.window.hide();
        }
    }

    /// vp を描けるパネルを返す。前回と同じパネルで足りればそれを使う。
    fn panel_for(&self, vp: &Rect) -> Option<Foreign> {
        let current = self.overlay.as_ref().map(|o| o.panel);
        current
            .filter(|p| p.is_alive_and_visible() && p.client_on_screen().contains(vp))
            .or_else(|| crate::win::find_panel(vp))
    }

    /// panel の子として重ねるウィンドウを用意し、panel の描き直しを受け取れるようにする
    fn overlay_on(&mut self, panel: Foreign) -> Option<&mut Overlay> {
        if self.overlay.as_ref().is_none_or(|o| o.panel != panel) {
            self.overlay = None; // 古いパネルからサブクラスを外し、ウィンドウを壊す
            let hook = Subclass::attach(panel, Some(panel_proc), PANEL_SUBCLASS_ID, self.host.hwnd() as usize)?;
            let window =
                self.overlay_class.create(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE, WS_CHILD, panel.0)?;
            self.overlay = Some(Overlay { _hook: hook, window, panel, placed: None });
            self.dirty = true;
        }
        self.overlay.as_mut()
    }

    /// 間隔を空け終わる時刻に、1 回だけ描き直す
    fn defer(&self, now: f64) {
        self.host.kill_timer(DEFER_TIMER);
        self.host.set_timer(DEFER_TIMER, ms_to_u32(self.next_at - now));
    }

    /// 見回りで、前回描いたときから表示範囲が変わっていないか
    fn unchanged_since_last(&self) -> bool {
        let (Some(last), Some(_)) = (self.last, self.overlay.as_ref()) else { return false };
        ae::query_viewport().is_ok_and(|vp| last == (vp.rect, vp.t_start, vp.t_end))
    }

    /// 1 フレーム。描けたかどうかを Status で返す。
    fn frame(&mut self, params: &Params, timing: &mut Timing) -> Status {
        let t0 = now_ms();
        self.last = None;
        let vp: Viewport = match ae::query_viewport() {
            Ok(vp) => vp,
            Err(e) => {
                self.hide();
                return if e == QueryError::Fault { Status::Fault } else { Status::NoView };
            }
        };
        let t1 = now_ms();

        let Some(panel) = self.panel_for(&vp.rect) else {
            self.hide();
            return Status::NoView;
        };
        if panel.root_is_minimized() {
            self.hide();
            return Status::Hidden;
        }
        if self.overlay_on(panel).is_none() {
            return Status::WindowError;
        }

        // パネルを取り込む
        let (cw, ch) = panel.client_size();
        let local = panel.screen_to_client(vp.rect);
        let Some(capture) = Dib::ensure(&mut self.capture, cw, ch) else {
            return Status::PaintError;
        };
        let Some(fallback) = capture_panel(panel, capture, &local) else {
            self.hide();
            return Status::PaintError;
        };
        self.used_fallback = fallback;
        let t2 = now_ms();

        // 背景にだけ線を置く
        let cols = grid::columns(usize::try_from(vp.rect.width()).unwrap_or(0), vp.t_start, vp.t_end, params);
        let (Some(capture), Some(out)) =
            (self.capture.as_ref(), Dib::ensure(&mut self.out, local.width(), local.height()))
        else {
            return Status::PaintError;
        };
        // Dib は幅 1 以上でしか作れないので、chunks_exact_mut に 0 は渡らない
        let Some(width) = usize::try_from(out.width()).ok().filter(|&w| w > 0) else {
            return Status::PaintError;
        };
        let left = usize::try_from(local.left).ok();
        let mut changed = std::mem::take(&mut self.dirty);
        for (y, out_row) in out.pixels_mut().chunks_exact_mut(width).enumerate() {
            let row = i32::try_from(y).ok().and_then(|y| capture.row(local.top + y));
            changed |= match (row, left) {
                (Some(row), Some(left)) => grid::paint_row(row, left, &cols, out_row),
                _ => grid::clear_row(out_row),
            };
        }
        let t3 = now_ms();

        // 置き直しと中身の差し替え
        let (Some(overlay), Some(out)) = (self.overlay.as_mut(), self.out.as_ref()) else {
            return Status::WindowError;
        };
        if overlay.placed != Some(local) || !overlay.window.is_visible() {
            overlay.window.place(local);
            overlay.placed = Some(local);
            changed = true;
        }
        if changed && !overlay.window.update_layered(out) {
            return Status::PaintError;
        }
        let t4 = now_ms();

        *timing = Timing { query: t1 - t0, capture: t2 - t1, render: t3 - t2, update: t4 - t3 };
        // 重いときは間隔を延ばす (最近の平均で決め、上限を設ける)
        let avg = update_avg(self.avg_cost, t4 - t0);
        self.avg_cost = Some(avg);
        self.next_at = t4 + idle_after(avg);
        self.last = Some((vp.rect, vp.t_start, vp.t_end));
        Status::Visible
    }
}

/// 描画範囲の中央の行が全部 0 (真っ黒) なら、取れていないとみなす
fn looks_empty(dib: &Dib, local: &Rect) -> bool {
    let y = i32::midpoint(local.top, local.bottom);
    let x = |v: i32| usize::try_from(v.max(0)).unwrap_or(0);
    let (x0, x1) = (x(local.left), x(local.right).min(x(dib.width())));
    // 下位 24 bit (RGB) がすべて 0 なら黒
    let black = |c: &u32| c.trailing_zeros() >= 24;
    dib.row(y).is_none_or(|row| row.get(x0..x1).is_none_or(|s| s.iter().all(black)))
}

/// パネルの見た目を dib に取る。ウィンドウ DC から取り (約 2ms)、取れていなければ PrintWindow (約 15ms) で取り直す。
/// 戻り値は、取れたときに代わりの経路を使ったか。
fn capture_panel(panel: Foreign, dib: &Dib, local: &Rect) -> Option<bool> {
    if panel.capture_into(dib, Capture::WindowDc) && !looks_empty(dib, local) {
        return Some(false);
    }
    panel.capture_into(dib, Capture::Print).then_some(true)
}

impl State {
    fn refresh(&mut self, trigger: Trigger, dispatched: f64) {
        let Some(r) = self.running.as_mut() else { return };
        let now = now_ms();
        if trigger == Trigger::Deferred {
            r.host.kill_timer(DEFER_TIMER);
        }
        if trigger == Trigger::Poll && r.unchanged_since_last() {
            self.counts.poll_skipped += 1;
            return;
        }
        if now < r.next_at {
            // 間隔を空けている最中。最後の状態を描き漏らさないよう、空け終わりに 1 回描く
            if trigger != Trigger::Poll {
                r.defer(now);
            }
            return;
        }
        self.status = r.frame(&self.params, &mut self.timing);
        if self.status == Status::Visible && r.used_fallback {
            self.counts.capture_fallback += 1;
        }
        // パネルの描き直しを反映した。最初の知らせからここまでが遅れ
        // (表示できなかったフレームでも消す。残すと次のフレームで古い時刻から数えてしまう)
        let first_paint = FIRST_PAINT_AT.take();
        let end = now_ms();
        if self.status == Status::Visible {
            self.stats.record(&self.timing);
            if let Some(at) = first_paint {
                let latency = end - at;
                self.stats.record_latency(latency);
                if latency > SLOW_MS && self.slow.len() < MAX_SLOW {
                    self.slow.push(SlowFrame {
                        at: end - self.started_at,
                        trigger,
                        latency,
                        queued: dispatched - at,
                        work: end - dispatched,
                        idle_before: at - self.last_frame_end,
                        busy_skips: BUSY_SKIPS.get(),
                    });
                }
            }
        }
        self.last_frame_end = end;
        match trigger {
            Trigger::Inline => self.counts.inline += 1,
            Trigger::Paint => self.counts.paint += 1,
            Trigger::Poll => self.counts.poll += 1,
            Trigger::Deferred => self.counts.deferred += 1,
            Trigger::Start => {}
        }
    }
}

// ------------------------------------------------------------ 外から呼ぶ操作

/// 描画を始める (動いていれば設定だけ変える)。今の状態を返す。
pub fn start(params: Params) -> Status {
    with_state(|s| {
        s.params = params;
        match s.running.as_mut() {
            Some(r) => {
                r.dirty = true;
                r.next_at = 0.0;
            }
            None => match Running::start() {
                Some(r) => {
                    s.running = Some(r);
                    s.counts = Counts::default();
                    s.slow.clear();
                    s.started_at = now_ms();
                    s.last_frame_end = s.started_at;
                    BUSY_SKIPS.set(0);
                }
                None => return Status::WindowError,
            },
        }
        s.refresh(Trigger::Start, now_ms());
        s.status
    })
    .unwrap_or(Status::WindowError)
}

pub fn stop() {
    with_state(|s| {
        s.running = None; // サブクラス、ウィンドウ、タイマー、DIB、クラスがここで全部片付く
        s.status = Status::Off;
    });
}

pub fn reset_stats() {
    with_state(|s| {
        s.stats.clear();
        s.counts = Counts::default();
        s.slow.clear();
        BUSY_SKIPS.set(0);
    });
}

#[derive(Serialize)]
pub struct StatusReport {
    pub state: Status,
    pub running: bool,
    pub params: (f64, u32, f64),
    pub ms: Timing,
    pub frames: Counts,
    pub stats: StatsReport,
    pub busy_skips: u64,
    pub slow: Vec<SlowFrame>,
}

pub fn report() -> Option<StatusReport> {
    with_state(|s| StatusReport {
        state: s.status,
        running: s.running.is_some(),
        params: (s.params.bpm, s.params.meter, s.params.offset),
        ms: s.timing,
        frames: s.counts,
        stats: s.stats.report(),
        busy_skips: BUSY_SKIPS.get(),
        slow: s.slow.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_and_stop_release_everything() {
        // AE の外では AfterFXLib.dll が無いので、描画は no-view で止まる。
        // ウィンドウとクラスを作って壊す経路だけを確かめる (2 回繰り返して、登録の取り残しが無いこと)。
        for _ in 0..2 {
            assert_eq!(start(Params::default()), Status::NoView);
            assert!(report().unwrap().running);
            stop();
            assert_eq!(report().unwrap().state, Status::Off);
            assert!(!report().unwrap().running);
        }
    }

    #[test]
    fn subclass_attach_and_detach() {
        // 自分で作ったウィンドウにパネル用のサブクラスを付け、メッセージが通ることと、外せることを確かめる
        let class = WindowClass::register("AE.BPMGridRs.Test", Some(overlay_proc)).unwrap();
        let host = class.create(0, 0, HWND_MESSAGE).unwrap();
        let target = class.create(0, 0, HWND_MESSAGE).unwrap();
        REFRESH_PENDING.set(false);
        let hook = Subclass::attach(Foreign(target.hwnd()), Some(panel_proc), PANEL_SUBCLASS_ID, host.hwnd() as usize);
        assert!(hook.is_some());
        // SAFETY: テストで作った自分のウィンドウに送るだけ
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(target.hwnd(), WM_SIZE, 0, 0) };
        assert!(REFRESH_PENDING.get(), "WM_SIZE で描き直しが積まれる");
        drop(hook);
        REFRESH_PENDING.set(false);
        // SAFETY: 同上
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(target.hwnd(), WM_SIZE, 0, 0) };
        assert!(!REFRESH_PENDING.get(), "外したあとは何も積まれない");
        drop((target, host, class));
    }

    #[test]
    fn paint_is_drawn_inline_unless_busy() {
        // WM_PAINT はその場で処理し (知らせを積まない)、状態を借りられないときだけ知らせに回す
        let class = WindowClass::register("AE.BPMGridRs.Test2", Some(overlay_proc)).unwrap();
        let host = class.create(0, 0, HWND_MESSAGE).unwrap();
        let target = class.create(0, 0, HWND_MESSAGE).unwrap();
        let _hook =
            Subclass::attach(Foreign(target.hwnd()), Some(panel_proc), PANEL_SUBCLASS_ID, host.hwnd() as usize).unwrap();
        // SAFETY: テストで作った自分のウィンドウに送るだけ
        let send = |msg| unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(target.hwnd(), msg, 0, 0) };

        REFRESH_PENDING.set(false);
        send(WM_PAINT);
        assert!(!REFRESH_PENDING.get(), "その場で処理したので知らせは積まない");

        let busy = STATE.with(|s| {
            let _held = s.borrow_mut();
            send(WM_PAINT);
            REFRESH_PENDING.get()
        });
        assert!(busy, "借りられないときは知らせに回す");
        REFRESH_PENDING.set(false);
        FIRST_PAINT_AT.set(None);
    }

    #[test]
    fn idle_time_follows_average_and_is_capped() {
        // 単発の重いフレームでは平均が少ししか上がらない
        let avg = [2.0, 2.0, 2.0, 70.0].into_iter().fold(None, |a, c| Some(update_avg(a, c))).unwrap();
        assert!((avg - 15.6).abs() < 0.01, "{avg}");
        // 直前 1 回 (70ms) で決めていた前の作りなら 210ms 待っていた
        assert!((idle_after(avg) - 46.8).abs() < 0.01);
        assert!((idle_after(2.0) - 6.0).abs() < 1e-9);
        assert!((idle_after(100.0) - MAX_IDLE_MS).abs() < 1e-9, "上限で止まる");
    }

    #[test]
    fn dib_recreated_only_on_resize() {
        let mut slot = None;
        let p1 = Dib::ensure(&mut slot, 16, 8).unwrap().dc();
        let p2 = Dib::ensure(&mut slot, 16, 8).unwrap().dc();
        assert_eq!(p1, p2);
        let d = Dib::ensure(&mut slot, 32, 4).unwrap();
        assert_eq!(d.pixels().len(), 32 * 4);
        assert_eq!(d.row(3).unwrap().len(), 32);
        assert!(d.row(4).is_none());
        drop(slot);
        assert!(Dib::new(0, 4).is_none());
    }
}
