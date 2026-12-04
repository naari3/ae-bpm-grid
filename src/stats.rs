//! 処理時間の記録と集計。Win32 にも AE にも依存しない。

use std::collections::VecDeque;

use serde::Serialize;

/// 直近 cap 件だけを残す記録
#[derive(Debug)]
pub struct Samples {
    cap: usize,
    values: VecDeque<f64>,
}

impl Samples {
    pub fn new(cap: usize) -> Samples {
        Samples { cap, values: VecDeque::with_capacity(cap) }
    }

    pub fn push(&mut self, v: f64) {
        if self.values.len() == self.cap {
            self.values.pop_front();
        }
        self.values.push_back(v);
    }

    pub fn clear(&mut self) {
        self.values.clear();
    }

    pub fn summary(&self) -> Option<Summary> {
        summarize(self.values.iter().copied())
    }
}

/// 件数、平均、中央値、95% 点、最大 (ms)
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Summary {
    pub n: usize,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

/// 百分位は「小さい方から数えて ceil(p * n) 番目」(最近傍法)
pub fn summarize(values: impl IntoIterator<Item = f64>) -> Option<Summary> {
    let mut v: Vec<f64> = values.into_iter().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    // pct パーセント点: ceil(pct * n / 100) 番目 (1 始まり)
    let at = |pct: usize| v.get((pct * n).div_ceil(100).clamp(1, n) - 1).copied();
    let round = |x: f64| (x * 100.0).round() / 100.0;
    Some(Summary {
        n,
        mean: round(v.iter().sum::<f64>() / n as f64),
        p50: round(at(50)?),
        p95: round(at(95)?),
        max: round(*v.last()?),
    })
}

/// 1 フレームの内訳 (ms)
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Timing {
    pub query: f64,
    pub capture: f64,
    pub render: f64,
    pub update: f64,
}

impl Timing {
    pub fn total(&self) -> f64 {
        self.query + self.capture + self.render + self.update
    }
}

const CAP: usize = 2000;

/// フレームごとの内訳と、AE の描き直しからこちらの描き直しまでの遅れ
#[derive(Debug)]
pub struct FrameStats {
    query: Samples,
    capture: Samples,
    render: Samples,
    update: Samples,
    total: Samples,
    latency: Samples,
}

impl Default for FrameStats {
    fn default() -> Self {
        FrameStats {
            query: Samples::new(CAP),
            capture: Samples::new(CAP),
            render: Samples::new(CAP),
            update: Samples::new(CAP),
            total: Samples::new(CAP),
            latency: Samples::new(CAP),
        }
    }
}

#[derive(Serialize)]
pub struct StatsReport {
    pub query: Option<Summary>,
    pub capture: Option<Summary>,
    pub render: Option<Summary>,
    pub update: Option<Summary>,
    pub total: Option<Summary>,
    /// AE がパネルを描き終えてから、こちらが線を差し替え終えるまで
    pub latency: Option<Summary>,
}

impl FrameStats {
    pub fn record(&mut self, t: &Timing) {
        self.query.push(t.query);
        self.capture.push(t.capture);
        self.render.push(t.render);
        self.update.push(t.update);
        self.total.push(t.total());
    }

    pub fn record_latency(&mut self, ms: f64) {
        self.latency.push(ms);
    }

    pub fn clear(&mut self) {
        for s in [&mut self.query, &mut self.capture, &mut self.render, &mut self.update, &mut self.total, &mut self.latency] {
            s.clear();
        }
    }

    pub fn report(&self) -> StatsReport {
        StatsReport {
            query: self.query.summary(),
            capture: self.capture.summary(),
            render: self.render.summary(),
            update: self.update.summary(),
            total: self.total.summary(),
            latency: self.latency.summary(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_of_1_to_100() {
        let s = summarize((1..=100).map(f64::from)).unwrap();
        assert_eq!(s, Summary { n: 100, mean: 50.5, p50: 50.0, p95: 95.0, max: 100.0 });
    }

    #[test]
    fn summary_small_and_empty() {
        assert_eq!(summarize([]), None);
        assert_eq!(summarize([f64::NAN]), None);
        let s = summarize([3.0, 1.0, 2.0]).unwrap();
        assert_eq!((s.n, s.p50, s.p95, s.max), (3, 2.0, 3.0, 3.0));
    }

    #[test]
    fn samples_keep_only_recent() {
        let mut s = Samples::new(3);
        for v in [1.0, 2.0, 3.0, 4.0, 5.0] {
            s.push(v);
        }
        let sum = s.summary().unwrap();
        assert_eq!((sum.n, sum.p50, sum.max), (3, 4.0, 5.0));
        s.clear();
        assert!(s.summary().is_none());
    }
}
