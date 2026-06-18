//! gpxdem-core の WASM バインディング。
//!
//! ブラウザ側の流れ:
//! 1. [`needed_tiles`] で必要な DEM タイル URL 一覧を得る
//! 2. JS が各タイルを fetch（404 はスキップ）
//! 3. 取得できたタイルを [`correct`] に渡し、補正 GPX と統計・プロファイルを得る
//!
//! 計算（内挿・累積標高・GPX 書換）は core に集約。WASM は I/O を持たない。

use std::collections::{HashMap, HashSet};

use gpxdem_core::{bilinear, correct_gpx, lonlat_frac_tile, trackpoints, DemProvider, Grid};
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

/// 優先データセット（高精度→全国）。値は (パス, ズーム)。
const DATASETS: &[(&str, u32)] = &[("dem5a", 15), ("dem", 14)];

#[derive(Serialize)]
struct TileReq {
    ds: String,
    z: u32,
    x: u32,
    y: u32,
    url: String,
}

#[derive(Deserialize)]
struct TileIn {
    ds: String,
    x: u32,
    y: u32,
    text: String,
}

#[derive(Serialize)]
struct ResultOut {
    output: String,
    n_trkpt: usize,
    n_corrected: usize,
    dist_km: f64,
    gain_before: f64,
    gain_after: f64,
    loss_before: f64,
    loss_after: f64,
    dist_m: Vec<f64>,
    ele_before: Vec<Option<f64>>,
    ele_after: Vec<Option<f64>>,
}

/// JS が渡してくれた DEM タイル辞書から標高を引く供給元。
struct DictProvider {
    /// (dataset, x, y) → パース済みグリッド
    tiles: HashMap<(String, u32, u32), Grid>,
}

impl DemProvider for DictProvider {
    fn elevation(&self, lat: f64, lon: f64) -> Option<f64> {
        for &(ds, z) in DATASETS {
            let (gx, gy) = lonlat_frac_tile(lat, lon, z);
            let (tx, ty) = (gx.floor() as u32, gy.floor() as u32);
            if let Some(g) = self.tiles.get(&(ds.to_string(), tx, ty)) {
                let px = (gx - tx as f64) * Grid::SIZE as f64;
                let py = (gy - ty as f64) * Grid::SIZE as f64;
                if let Some(v) = bilinear(g, px, py) {
                    return Some(v);
                }
            }
        }
        None
    }
}

/// 軌跡をカバーする DEM タイル URL 一覧（両データセット分）。
#[wasm_bindgen]
pub fn needed_tiles(gpx: &str) -> Result<JsValue, JsValue> {
    let pts = trackpoints(gpx);
    let mut reqs: Vec<TileReq> = Vec::new();
    for &(ds, z) in DATASETS {
        let mut seen: HashSet<(u32, u32)> = HashSet::new();
        for &(lat, lon) in &pts {
            if !lat.is_finite() || !lon.is_finite() {
                continue;
            }
            let (gx, gy) = lonlat_frac_tile(lat, lon, z);
            let (x, y) = (gx.floor() as u32, gy.floor() as u32);
            if seen.insert((x, y)) {
                reqs.push(TileReq {
                    ds: ds.to_string(),
                    z,
                    x,
                    y,
                    url: format!("https://cyberjapandata.gsi.go.jp/xyz/{ds}/{z}/{x}/{y}.txt"),
                });
            }
        }
    }
    serde_wasm_bindgen::to_value(&reqs).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// 取得済みタイルを使って GPX の標高を DEM 補正する。
#[wasm_bindgen]
pub fn correct(gpx: &str, tiles: JsValue, gain_threshold: f64) -> Result<JsValue, JsValue> {
    let tiles_in: Vec<TileIn> =
        serde_wasm_bindgen::from_value(tiles).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let mut map: HashMap<(String, u32, u32), Grid> = HashMap::new();
    for t in tiles_in {
        map.insert((t.ds, t.x, t.y), Grid::parse(&t.text));
    }
    let provider = DictProvider { tiles: map };
    let r = correct_gpx(gpx, &provider, gain_threshold)
        .map_err(|e| JsValue::from_str(&e))?;
    let out = ResultOut {
        output: r.output,
        n_trkpt: r.n_trkpt,
        n_corrected: r.n_corrected,
        dist_km: r.dist_km,
        gain_before: r.gain_before,
        gain_after: r.gain_after,
        loss_before: r.loss_before,
        loss_after: r.loss_after,
        dist_m: r.dist_m,
        ele_before: r.ele_before,
        ele_after: r.ele_after,
    };
    serde_wasm_bindgen::to_value(&out).map_err(|e| JsValue::from_str(&e.to_string()))
}
