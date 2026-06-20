//! gpxdem-core の WASM バインディング。
//!
//! ブラウザ側の流れ:
//! 1. `is_gpx_in_japan` で日本国内のみのトラックか判定。
//! 2. 国内の場合:
//!    - `needed_tiles` で必要な GSI タイル URL 一覧を得て、JS が各タイルを fetch。
//!    - 取得できたタイルを `{ tiles: [...] }` として `correct` に渡す。
//! 3. 海外を含む場合:
//!    - `get_trackpoints` でトラックポイント一覧を取得。
//!    - JS が一括で Open-Meteo API を呼び出し標高を取得。
//!    - 取得できた標高リストを `{ elevations: [...] }` として `correct` に渡す。

use std::collections::{HashMap, HashSet};

use gpxdem_core::{bilinear, correct_gpx, is_in_japan, lonlat_frac_tile, trackpoints, DemProvider, Grid, MapProvider};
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

#[derive(Deserialize)]
struct PointEle {
    lat: f64,
    lon: f64,
    ele: Option<f64>,
}

#[derive(Deserialize)]
struct CorrectInput {
    tiles: Option<Vec<TileIn>>,
    elevations: Option<Vec<PointEle>>,
}

#[derive(Serialize)]
struct Point {
    lat: f64,
    lon: f64,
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
    tiles: HashMap<(String, u32, u32), Grid>,
}

impl DemProvider for DictProvider {
    fn elevation(&self, lat: f64, lon: f64) -> Option<f64> {
        for &(ds, z) in DATASETS {
            let (gx, gy) = lonlat_frac_tile(lat, lon, z);
            let (tx, ty) = (gx.floor() as u32, gy.floor() as u32);
            if let Some(g) = self.tiles.get(&(ds.to_string(), tx, ty)) {
                let px = (gx - tx as f64) * g.width as f64;
                let py = (gy - ty as f64) * g.height as f64;
                if let Some(v) = bilinear(g, px, py) {
                    return Some(v);
                }
            }
        }
        None
    }
}

/// GPX トラックが日本国内のみに収まっているか判定する。
#[wasm_bindgen]
pub fn is_gpx_in_japan(gpx: &str) -> bool {
    let pts = trackpoints(gpx);
    if pts.is_empty() {
        return true;
    }
    pts.iter().all(|&(lat, lon)| is_in_japan(lat, lon))
}

/// GPX の全トラックポイント座標を抽出する。
#[wasm_bindgen]
pub fn get_trackpoints(gpx: &str) -> Result<JsValue, JsValue> {
    let pts = trackpoints(gpx);
    let out: Vec<Point> = pts.into_iter().map(|(lat, lon)| Point { lat, lon }).collect();
    serde_wasm_bindgen::to_value(&out).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// 軌跡をカバーする GSI DEM タイル URL 一覧。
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

/// 取得済みデータを使って GPX の標高を補正する。
#[wasm_bindgen]
pub fn correct(gpx: &str, input: JsValue, gain_threshold: f64) -> Result<JsValue, JsValue> {
    let inp: CorrectInput =
        serde_wasm_bindgen::from_value(input).map_err(|e| JsValue::from_str(&e.to_string()))?;

    let r = if let Some(elevations) = inp.elevations {
        let mut map = HashMap::new();
        for p in elevations {
            if let Some(ele) = p.ele {
                map.insert((p.lat.to_bits(), p.lon.to_bits()), ele);
            }
        }
        let provider = MapProvider { map };
        correct_gpx(gpx, &provider, gain_threshold)
            .map_err(|e| JsValue::from_str(&e))?
    } else if let Some(tiles_in) = inp.tiles {
        let mut map: HashMap<(String, u32, u32), Grid> = HashMap::new();
        for t in tiles_in {
            map.insert((t.ds, t.x, t.y), Grid::parse(&t.text));
        }
        let provider = DictProvider { tiles: map };
        correct_gpx(gpx, &provider, gain_threshold)
            .map_err(|e| JsValue::from_str(&e))?
    } else {
        return Err(JsValue::from_str("Invalid input: neither tiles nor elevations provided"));
    };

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
