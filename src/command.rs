//! `ExtendScript` から来る文字列のコマンドと、その応答。

use std::str::FromStr;

use serde_json::json;

use crate::ae;
use crate::grid::{Params, ParamsError};
use crate::overlay;

#[derive(Debug, PartialEq)]
pub enum Command {
    /// "120,4,0": 描画を始める / 設定を変える
    Start(Params),
    /// "off"
    Stop,
    /// "diag": 内部関数の解決結果
    Diag,
    /// "viewport": タイムラインの描画範囲
    Viewport,
    /// "windows": 候補のパネルウィンドウ
    Windows,
    /// "status": 状態と処理時間
    Status,
    /// "probe:on" / "probe:off" / "probe:reset" / "probe" (実験用: パネルに届くメッセージを数える)
    Probe(ProbeOp),
    /// "stats:reset": 処理時間の記録を消す
    ResetStats,
}

#[derive(Debug, PartialEq)]
pub enum ProbeOp {
    On,
    Off,
    Reset,
    Report,
}

impl FromStr for Command {
    type Err = ParamsError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "off" => Command::Stop,
            "diag" => Command::Diag,
            "viewport" => Command::Viewport,
            "windows" => Command::Windows,
            "status" => Command::Status,
            "probe:on" => Command::Probe(ProbeOp::On),
            "probe:off" => Command::Probe(ProbeOp::Off),
            "probe:reset" => Command::Probe(ProbeOp::Reset),
            "probe" => Command::Probe(ProbeOp::Report),
            "stats:reset" => Command::ResetStats,
            _ => Command::Start(s.parse()?),
        })
    }
}

/// 1 つのコマンドを実行し、ExtendScript に返す文字列を作る
pub fn run(input: &str) -> String {
    let cmd = match input.parse::<Command>() {
        Ok(c) => c,
        Err(e) => return format!("bad-params: {e}"),
    };
    match cmd {
        Command::Stop => {
            crate::probe::off();
            overlay::stop();
            "off".into()
        }
        Command::Probe(op) => match op {
            ProbeOp::On => {
                let panel = ae::query_viewport().ok().and_then(|v| crate::win::find_panel(&v.rect));
                match panel {
                    Some(p) if crate::probe::on(p.0) => crate::probe::report().to_string(),
                    _ => "no-panel".into(),
                }
            }
            ProbeOp::Off => {
                crate::probe::off();
                "ok".into()
            }
            ProbeOp::Reset => {
                crate::probe::reset();
                "ok".into()
            }
            ProbeOp::Report => crate::probe::report().to_string(),
        },
        Command::Start(p) => match ae::api() {
            Ok(_) => overlay::start(p).as_str().into(),
            Err(_) => "unsupported".into(),
        },
        Command::Diag => {
            let api = ae::api();
            json!({
                "impl": "rust",
                "ready": api.is_ok(),
                "error": api.as_ref().err().map(ToString::to_string),
                "version": ae::version(),
                "outlineDir": api.as_ref().ok().map(|a| a.outline_dir),
                "columnRectSlot": api.as_ref().ok().map(|a| format!("0x{:X}", a.column_rect_slot)),
            })
            .to_string()
        }
        Command::Viewport => match ae::query_viewport() {
            Ok(vp) => json!({ "result": "ok", "viewport": vp }).to_string(),
            Err(e) => json!({ "result": e }).to_string(),
        },
        Command::Windows => {
            let target = ae::query_viewport().ok().map(|v| v.rect);
            let chosen = target.as_ref().and_then(crate::win::find_panel).map(|w| format!("{:p}", w.0));
            let candidates: Vec<_> = crate::win::panels()
                .into_iter()
                .map(|(w, r)| json!({ "hwnd": format!("{:p}", w.0), "client": r }))
                .collect();
            json!({ "target": target, "chosen": chosen, "candidates": candidates }).to_string()
        }
        Command::Status => overlay::report()
            .and_then(|r| serde_json::to_string(&r).ok())
            .unwrap_or_else(|| "busy".into()),
        Command::ResetStats => {
            overlay::reset_stats();
            "ok".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_commands() {
        assert_eq!("off".parse(), Ok(Command::Stop));
        assert_eq!("status".parse(), Ok(Command::Status));
        assert_eq!("120,4,0".parse(), Ok(Command::Start(Params::default())));
        assert_eq!("capture:print".parse::<Command>(), Err(ParamsError::Format), "取り込み方式の切り替えはもう無い");
    }

    #[test]
    fn outside_ae() {
        // AE の外では内部関数が無いので unsupported。diag は理由を JSON で返す。
        assert_eq!(run("120,4,0"), "unsupported");
        let d: serde_json::Value = serde_json::from_str(&run("diag")).unwrap();
        assert_eq!(d["ready"], false);
        assert_eq!(d["error"], "AfterFXLib.dll is not loaded");
        assert!(run("0,4,0").starts_with("bad-params"));
    }
}
