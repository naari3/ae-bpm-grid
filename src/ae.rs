//! AfterFXLib.dll の内部関数を、ビルド固有のアドレスを使わずに呼ぶ層。
//!
//! - 関数はマングル名で `GetProcAddress` する
//! - タイムラインのオブジェクトは RTTI のクラス名で確かめる
//! - 列の矩形を返す仮想関数のスロット番号は、`TimeNeedle_Scrub` のコードから読み取る
//!
//! 外に出すのは [`api`] と [`query_viewport`] だけで、どちらも安全な関数。
//! AE 側で例外が出ても SEH で受け止め、[`QueryError::Fault`] にする。

use std::ffi::{CStr, c_void};
use std::fmt;
use std::ptr::{NonNull, null_mut};
use std::sync::OnceLock;

use serde::Serialize;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, GetProcAddress};
use windows_sys::w;

use crate::geom::Rect;
use crate::num::round_to_i32;
use crate::slot;

// ------------------------------------------------------------ AE の型

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TTime {
    value: i32,
    scale: u32,
}

impl TTime {
    fn seconds(self) -> Option<f64> {
        (self.scale != 0).then(|| f64::from(self.value) / f64::from(self.scale))
    }
}

/// Mac 由来の並び (top, left, bottom, right)
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, Serialize)]
pub struct LongRect {
    pub top: i32,
    pub left: i32,
    pub bottom: i32,
    pub right: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PointF {
    x: f32,
    y: f32,
}

impl PointF {
    /// 値渡しの PointT<float> は 8 バイトの整数レジスタで渡る
    fn packed(self) -> u64 {
        u64::from(self.x.to_bits()) | (u64::from(self.y.to_bits()) << 32)
    }
}

/// `CComposition::GetItemTime` の種類 (値の意味は呼ばれ方からの推測)
#[derive(Clone, Copy)]
#[repr(i32)]
enum ItemTime {
    Duration = 2,
    ViewStart = 4,
    ViewEnd = 5,
}

/// 列の ID (タイムラインのレイヤーバーを描く列と思われる)
const COLUMN_TIMELINE: i32 = 0x13;
/// `CView::CoordXf` の種類 1: パネル内の座標 → スクリーン座標 (実測)
const COORD_TO_SCREEN: i32 = 1;
const TIMELINE_CLASS: &[u8] = b".?AVCTLOutlinePano@@";

type Ptr = *mut c_void;

mod sym {
    use std::ffi::CStr;
    pub const GET_ACTIVE_COMP: &CStr = c"?GetActiveComp@@YAPEAVBEE_CompItem@@XZ";
    pub const GET_CCOMP: &CStr = c"?GetCComp@@YAPEAVCComposition@@PEAVBEE_Item@@E@Z";
    pub const GET_ITEM_TIME: &CStr = c"?GetItemTime@CComposition@@UEAAPEAUT_Time@@W4FEE_ItemTimeType@@PEAU2@@Z";
    pub const GET_OUTLINE_DIR_COMP: &CStr = c"?GetOutlineDir@CComposition@@QEAAPEAVCOutlineDir@@XZ";
    pub const GET_OUTLINE_DIR_ITEM: &CStr = c"?GetOutlineDir@CItem@@QEAAPEAVCOutlineDir@@XZ";
    pub const GET_OUTLINE_PANO: &CStr = c"?GetOutlinePano@COutlineDir@@QEAA?ATCOutlinePanoUnion@@XZ";
    pub const REALLY_VISIBLE: &CStr = c"?ReallyVisible@CPane@@UEAAEXZ";
    pub const GET_APERTURE: &CStr = c"?GetAperture@CPane@@UEAAAEBULongRect@@XZ";
    pub const COORD_XF: &CStr = c"?CoordXf@CView@@QEAA?AV?$PointT@M@geom@dvacore@@W4FEE_CoordFxType@@V234@@Z";
    pub const TIME_NEEDLE_SCRUB: &CStr = c"?TimeNeedle_Scrub@CTLOutlinePano@@QEAAXAEBUT_Time@@@Z";
}

// ------------------------------------------------------------ 解決

/// どちらの `GetOutlineDir` を使っているか (24 は CItem 版しかない)
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutlineDirSymbol {
    Composition,
    Item,
}

type FnGetActiveComp = unsafe extern "system" fn() -> Ptr;
type FnGetCComp = unsafe extern "system" fn(Ptr, u8) -> Ptr;
type FnGetItemTime = unsafe extern "system" fn(Ptr, ItemTime, *mut TTime) -> *mut TTime;
type FnGetOutlineDir = unsafe extern "system" fn(Ptr) -> Ptr;
/// 共用体の戻り値は隠しポインタで返る
type FnGetOutlinePano = unsafe extern "system" fn(Ptr, *mut Ptr) -> *mut Ptr;
type FnReallyVisible = unsafe extern "system" fn(Ptr) -> u8;
type FnGetAperture = unsafe extern "system" fn(Ptr) -> *const LongRect;
type FnCoordXf = unsafe extern "system" fn(Ptr, *mut PointF, i32, u64) -> *mut PointF;
type FnColumnRect = unsafe extern "system" fn(Ptr, *mut i16, i32) -> Ptr;
type FarProc = unsafe extern "system" fn() -> isize;

/// AE の内部関数の表。プロセスにつき 1 回だけ作る。
pub struct Api {
    module: Module,
    pub outline_dir: OutlineDirSymbol,
    /// 列の矩形を返す仮想関数の、vtable 内のバイトオフセット
    pub column_rect_slot: u32,
    get_active_comp: FnGetActiveComp,
    get_ccomp: FnGetCComp,
    get_item_time: FnGetItemTime,
    get_outline_dir: FnGetOutlineDir,
    get_outline_pano: FnGetOutlinePano,
    really_visible: FnReallyVisible,
    get_aperture: FnGetAperture,
    coord_xf: FnCoordXf,
}

#[derive(Debug, Clone)]
pub enum ResolveError {
    NotLoaded,
    MissingExport(&'static CStr),
    ColumnRectSlotNotFound,
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::NotLoaded => f.write_str("AfterFXLib.dll is not loaded"),
            ResolveError::MissingExport(s) => write!(f, "missing export {}", s.to_string_lossy()),
            ResolveError::ColumnRectSlotNotFound => f.write_str("column rect slot not found"),
        }
    }
}

/// `AfterFXLib.dll` の範囲。ポインタがこの中を指しているかを確かめるのに使う。
#[derive(Clone, Copy)]
struct Module {
    base: usize,
    size: usize,
}

impl Module {
    fn contains(&self, p: usize, len: usize) -> bool {
        p >= self.base && p.checked_add(len).is_some_and(|end| end <= self.base + self.size)
    }

    /// 範囲内なら、そこから len バイトを読む
    fn bytes(&self, p: usize, len: usize) -> Option<&'static [u8]> {
        if !self.contains(p, len) {
            return None;
        }
        // SAFETY: 範囲はモジュールのイメージの中。イメージは AE が読み込んだまま、プロセスの終わりまで残る
        Some(unsafe { std::slice::from_raw_parts(p as *const u8, len) })
    }

    fn read_usize(&self, p: usize) -> Option<usize> {
        self.bytes(p, 8)?.try_into().ok().map(usize::from_le_bytes)
    }

    fn read_u32(&self, p: usize) -> Option<u32> {
        self.bytes(p, 4)?.try_into().ok().map(u32::from_le_bytes)
    }
}

static API: OnceLock<Result<Api, ResolveError>> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();

/// 内部関数の表。初回に解決し、以後は同じ結果を返す。
pub fn api() -> Result<&'static Api, &'static ResolveError> {
    API.get_or_init(Api::resolve).as_ref()
}

/// `AfterFXLib.dll` の `FileVersion` (読めなければ空)
pub fn version() -> &'static str {
    VERSION.get_or_init(|| afterfx_lib().map(file_version).unwrap_or_default())
}

fn afterfx_lib() -> Option<HMODULE> {
    // SAFETY: 名前で、既に読み込まれたモジュールを探すだけ
    let lib = unsafe { GetModuleHandleW(w!("AfterFXLib.dll")) };
    // SAFETY: 同上
    let exe = unsafe { GetModuleHandleW(w!("AfterFX.exe")) };
    (!lib.is_null() && !exe.is_null()).then_some(lib)
}

fn proc_addr(m: HMODULE, name: &'static CStr) -> Result<FarProc, ResolveError> {
    // SAFETY: m は読み込み済みのモジュール、name は NUL 終端
    unsafe { GetProcAddress(m, name.as_ptr().cast()) }.ok_or(ResolveError::MissingExport(name))
}

/// `FARPROC` を、マングル名から読み取ったシグネチャ `$ty` の関数ポインタにする
macro_rules! cast_fn {
    ($f:expr => $ty:ty) => {
        // SAFETY: シグネチャは AE のマングル名から読み取ったもの。関数ポインタどうしの変換
        unsafe { std::mem::transmute::<FarProc, $ty>($f) }
    };
}

/// 読み込み済みモジュールの `SizeOfImage`
fn image_size(base: usize) -> Option<usize> {
    // PE ヘッダ: DOS ヘッダの +0x3C に NT ヘッダの位置 (e_lfanew)、PE32+ の SizeOfImage は NT ヘッダの +0x50
    // SAFETY: 読み込み済みモジュールの先頭は DOS ヘッダ (少なくとも 0x40 バイト)
    let lfanew = unsafe { ((base + 0x3C) as *const i32).read_unaligned() };
    let nt = base.checked_add(usize::try_from(lfanew).ok()?)?;
    // SAFETY: e_lfanew が指す NT ヘッダは、同じモジュールのヘッダの中
    let size = unsafe { ((nt + 0x50) as *const u32).read_unaligned() };
    usize::try_from(size).ok()
}

impl Api {
    fn resolve() -> Result<Self, ResolveError> {
        let m = afterfx_lib().ok_or(ResolveError::NotLoaded)?;
        let base = m as usize;
        let module = Module { base, size: image_size(base).ok_or(ResolveError::NotLoaded)? };

        let (get_outline_dir, outline_dir) = match proc_addr(m, sym::GET_OUTLINE_DIR_COMP) {
            Ok(f) => (f, OutlineDirSymbol::Composition),
            // CComposition の先頭は CItem (mdisp 0) なので、そのまま渡せる
            Err(_) => (proc_addr(m, sym::GET_OUTLINE_DIR_ITEM)?, OutlineDirSymbol::Item),
        };

        let scrub = proc_addr(m, sym::TIME_NEEDLE_SCRUB)? as usize;
        let column_rect_slot = module
            .bytes(follow_jumps(&module, scrub), slot::SCAN_LEN)
            .and_then(slot::find_column_rect_slot)
            .ok_or(ResolveError::ColumnRectSlotNotFound)?;

        Ok(Self {
            module,
            outline_dir,
            column_rect_slot,
            get_active_comp: cast_fn!(proc_addr(m, sym::GET_ACTIVE_COMP)? => FnGetActiveComp),
            get_ccomp: cast_fn!(proc_addr(m, sym::GET_CCOMP)? => FnGetCComp),
            get_item_time: cast_fn!(proc_addr(m, sym::GET_ITEM_TIME)? => FnGetItemTime),
            // どちらの GetOutlineDir も (this) -> COutlineDir*
            get_outline_dir: cast_fn!(get_outline_dir => FnGetOutlineDir),
            get_outline_pano: cast_fn!(proc_addr(m, sym::GET_OUTLINE_PANO)? => FnGetOutlinePano),
            really_visible: cast_fn!(proc_addr(m, sym::REALLY_VISIBLE)? => FnReallyVisible),
            get_aperture: cast_fn!(proc_addr(m, sym::GET_APERTURE)? => FnGetAperture),
            coord_xf: cast_fn!(proc_addr(m, sym::COORD_XF)? => FnCoordXf),
        })
    }
}

/// インクリメンタルリンクの jmp thunk を辿る
fn follow_jumps(module: &Module, mut f: usize) -> usize {
    for _ in 0..4 {
        let Some(&[0xE9, a, b, c, d]) = module.bytes(f, 5) else { break };
        let Ok(rel) = isize::try_from(i32::from_le_bytes([a, b, c, d])) else { break };
        f = f.wrapping_add_signed(5 + rel);
    }
    f
}

fn file_version(m: HMODULE) -> String {
    try_file_version(m).unwrap_or_default()
}

fn try_file_version(m: HMODULE) -> Option<String> {
    let mut path = [0u16; 520];
    let cap = u32::try_from(path.len()).ok()?;
    // SAFETY: バッファの長さを渡している
    let n = unsafe { GetModuleFileNameW(m, path.as_mut_ptr(), cap) };
    if n == 0 {
        return None;
    }
    // SAFETY: path は NUL 終端
    let len = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), null_mut()) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; usize::try_from(len).ok()?];
    // SAFETY: buf は len バイト確保してある
    if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, len, buf.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    let mut fi: *mut c_void = null_mut();
    let mut fi_len = 0u32;
    // SAFETY: buf は GetFileVersionInfoW が埋めたもの。書き込み先は自分の変数
    if unsafe { VerQueryValueW(buf.as_ptr().cast(), w!("\\"), &raw mut fi, &raw mut fi_len) } == 0 || fi.is_null() {
        return None;
    }
    // SAFETY: ルート ("\") の値は VS_FIXEDFILEINFO で、buf の中を指す (buf はここで生きている)
    let fi = unsafe { &*fi.cast::<VS_FIXEDFILEINFO>() };
    Some(format!(
        "{}.{}.{}.{}",
        fi.dwFileVersionMS >> 16,
        fi.dwFileVersionMS & 0xFFFF,
        fi.dwFileVersionLS >> 16,
        fi.dwFileVersionLS & 0xFFFF
    ))
}

// ------------------------------------------------------------ 問い合わせ

/// タイムラインの描画範囲
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Viewport {
    /// スクリーン座標
    pub rect: Rect,
    /// rect の左端 / 右端に当たるコンプ時間 (秒)
    pub t_start: f64,
    pub t_end: f64,
    pub raw: RawGeometry,
}

/// デバッグ用の生の値
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct RawGeometry {
    pub view_start: f64,
    pub view_end: f64,
    pub comp_duration: f64,
    pub x_view_start: f32,
    pub x_view_end: f32,
    /// (top, left, bottom, right)
    pub column: [i16; 4],
    pub aperture: LongRect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueryError {
    Unsupported,
    NoComp,
    NoTimeline,
    NotTimelineClass,
    Hidden,
    BadGeometry,
    /// AE 側で例外が出た
    Fault,
}

/// アクティブなコンプのタイムラインの描画範囲。AE 側で例外が出ても落ちない。
pub fn query_viewport() -> Result<Viewport, QueryError> {
    let api = api().map_err(|_| QueryError::Unsupported)?;
    // SAFETY: 内部関数の呼び出しは SEH で包む。ポインタはモジュールの範囲と RTTI で確かめてから辿る
    microseh::try_seh(|| unsafe { api.query() }).unwrap_or(Err(QueryError::Fault))
}

impl Api {
    /// obj の動的な型が、RTTI の名前 mangled のクラスか
    ///
    /// # Safety
    /// obj は vtable を持つオブジェクトを指すこと
    unsafe fn is_class(&self, obj: NonNull<c_void>, mangled: &[u8]) -> bool {
        let m = &self.module;
        // SAFETY: 呼び出し側の約束により、obj の先頭は vtable へのポインタ
        let vtbl = unsafe { obj.cast::<usize>().read() };
        // vtable の 1 つ前に RTTICompleteObjectLocator へのポインタ
        let Some(col) = vtbl.checked_sub(8).and_then(|p| m.read_usize(p)) else { return false };
        // signature = 1 (x64), offset = 0, pTypeDescriptor は +12 の RVA。名前は TypeDescriptor の +16
        let (Some(1), Some(0), Some(td)) = (m.read_u32(col), m.read_u32(col + 4), m.read_u32(col + 12)) else {
            return false;
        };
        let Ok(td) = usize::try_from(td) else { return false };
        m.bytes(m.base + td + 16, mangled.len() + 1)
            .and_then(|name| name.split_last())
            .is_some_and(|(&nul, name)| name == mangled && nul == 0)
    }

    /// # Safety
    /// pano は `CTLOutlinePano` を指すこと
    unsafe fn to_screen(&self, pano: Ptr, x: i32, y: i32) -> PointF {
        let mut out = PointF::default();
        let p = PointF { x: x as f32, y: y as f32 };
        // SAFETY: 呼び出し側の約束により pano は CView の派生。out は書き込み先
        unsafe { (self.coord_xf)(pano, &raw mut out, COORD_TO_SCREEN, p.packed()) };
        out
    }

    /// # Safety
    /// comp は `CComposition` を指すこと
    unsafe fn seconds(&self, comp: Ptr, kind: ItemTime) -> Option<f64> {
        let mut t = TTime::default();
        // SAFETY: 呼び出し側の約束により comp は CComposition。t は書き込み先
        unsafe { (self.get_item_time)(comp, kind, &raw mut t) };
        t.seconds()
    }

    /// # Safety
    /// AE の UI スレッドから、SEH で包んで呼ぶこと
    unsafe fn query(&self) -> Result<Viewport, QueryError> {
        use QueryError::{BadGeometry, Hidden, NoComp, NoTimeline, NotTimelineClass};
        let nn = |p: Ptr, e| NonNull::new(p).ok_or(e);

        // SAFETY: 引数を取らない。AE の UI スレッドから呼んでいる
        let item = nn(unsafe { (self.get_active_comp)() }, NoComp)?;
        // SAFETY: item は GetActiveComp が返したアイテム
        let comp = nn(unsafe { (self.get_ccomp)(item.as_ptr(), 0) }, NoComp)?.as_ptr();
        // SAFETY: comp は GetCComp が返した CComposition
        let dir = nn(unsafe { (self.get_outline_dir)(comp) }, NoTimeline)?;
        let mut pano = null_mut();
        // SAFETY: dir は GetOutlineDir が返した COutlineDir。戻り値は pano に書かれる
        unsafe { (self.get_outline_pano)(dir.as_ptr(), &raw mut pano) };
        let pano = nn(pano, NoTimeline)?;
        // SAFETY: pano は AE のパネルのオブジェクトで、vtable を持つ
        if !unsafe { self.is_class(pano, TIMELINE_CLASS) } {
            return Err(NotTimelineClass);
        }
        let pano = pano.as_ptr();
        // SAFETY: pano は CTLOutlinePano (CPane の派生) と確かめた
        if unsafe { (self.really_visible)(pano) } == 0 {
            return Err(Hidden);
        }

        // 列の矩形を返す仮想関数。スロットの中身がモジュール内を指しているか確かめてから呼ぶ
        // SAFETY: pano の先頭は vtable へのポインタ
        let vtbl = unsafe { pano.cast::<usize>().read() };
        let slot = usize::try_from(self.column_rect_slot).map_err(|_| NotTimelineClass)?;
        let f = self.module.read_usize(vtbl + slot).ok_or(NotTimelineClass)?;
        if !self.module.contains(f, 1) {
            return Err(NotTimelineClass);
        }
        // SAFETY: f は CTLOutlinePano の vtable の、列の矩形を返す仮想関数 (TimeNeedle_Scrub の呼び方から特定)
        let column_rect = unsafe { std::mem::transmute::<usize, FnColumnRect>(f) };
        let mut column = [0i16; 4]; // top, left, bottom, right
        // SAFETY: column は short 4 つの書き込み先
        unsafe { column_rect(pano, column.as_mut_ptr(), COLUMN_TIMELINE) };

        // SAFETY: pano は CPane の派生。返るのはパネルが持つ矩形への参照
        let aperture_ptr = unsafe { (self.get_aperture)(pano) };
        // SAFETY: 上の参照はパネルが生きている間有効で、ここで値として写す
        let aperture = unsafe { aperture_ptr.as_ref() }.copied().ok_or(BadGeometry)?;
        let mut raw = RawGeometry { column, aperture, ..Default::default() };
        let [_, l, _, r] = column.map(i32::from);
        let r = r.min(aperture.right);
        if l + 8 >= r - 7 || aperture.bottom <= aperture.top {
            return Err(BadGeometry);
        }

        // 表示範囲の両端は、列の端から内側に 8px / 7px 入った位置にある (元の DLL と同じ)
        // SAFETY: pano は CTLOutlinePano と確かめた (以下 3 つも同じ)
        let start = unsafe { self.to_screen(pano, l + 8, aperture.top) };
        // SAFETY: 同上
        let end = unsafe { self.to_screen(pano, r - 7, aperture.bottom) };
        // SAFETY: 同上
        let col_left = unsafe { self.to_screen(pano, l + 1, aperture.top) };
        // SAFETY: 同上
        let col_right = unsafe { self.to_screen(pano, r, aperture.bottom) };

        // SAFETY: comp は GetCComp が返した CComposition (以下 2 つも同じ)
        let t0 = unsafe { self.seconds(comp, ItemTime::ViewStart) }.ok_or(BadGeometry)?;
        // SAFETY: 同上
        let t1 = unsafe { self.seconds(comp, ItemTime::ViewEnd) }.ok_or(BadGeometry)?;
        // SAFETY: 同上
        let dur = unsafe { self.seconds(comp, ItemTime::Duration) }.ok_or(BadGeometry)?;
        raw.view_start = t0;
        raw.view_end = t1;
        raw.comp_duration = dur;
        raw.x_view_start = start.x;
        raw.x_view_end = end.x;
        if start.x >= end.x {
            return Err(BadGeometry);
        }
        let sec_per_px = (t1 - t0) / f64::from(end.x - start.x);

        // 表示開始が 0 より後なら列の左端まで、そうでなければ時刻 0 の位置から描く。右端も同様
        let px = |v: f32| round_to_i32(v).ok_or(BadGeometry);
        let rect = Rect {
            left: px(if t0 > 0.0 { col_left.x } else { start.x })?,
            top: px(start.y)?,
            right: px(if dur > t1 { col_right.x } else { end.x })?,
            bottom: px(end.y)?,
        };
        let t_start = t0 + (f64::from(rect.left) - f64::from(start.x)) * sec_per_px;
        let t_end = t1 + (f64::from(rect.right) - f64::from(end.x)) * sec_per_px;
        let span = t_end - t_start;
        if rect.is_empty() || !span.is_finite() || span <= 0.0 {
            return Err(BadGeometry);
        }
        Ok(Viewport { rect, t_start, t_end, raw })
    }
}
