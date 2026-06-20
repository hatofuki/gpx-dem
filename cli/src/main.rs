//! `dem-fix` — GPX の標高を国土地理院 DEM（日本国内）および SRTM/Open-Meteo（日本国外）で補正する CLI。
//!
//! 例: `dem-fix in.gpx -o out.gpx`
//! 出典: 国土地理院（https://maps.gsi.go.jp/development/ichiran.html）
//!       AWS Open Data / Mapzen Skadi SRTM
//!       Open-Meteo API（https://open-meteo.com/）

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::PathBuf;

use clap::Parser;
use flate2::read::GzDecoder;
use gpxdem_core::{bilinear, correct_gpx, is_in_japan, lonlat_frac_tile, DemProvider, Grid, MapProvider};

type TileKey = (&'static str, u32, u32);

#[derive(clap::ValueEnum, Clone, Debug, Copy, PartialEq, Eq)]
enum GlobalSource {
    /// Mapzen Skadi SRTM HGT (30m, オフラインキャッシュ対応)
    Srtm,
    /// Open-Meteo Elevation API (30m, Copernicus DEM, オンライン一括取得)
    OpenMeteo,
}

#[derive(Parser)]
#[command(name = "dem-fix", about = "GPX の標高を国土地理院 DEM および SRTM/Open-Meteo で補正する")]
struct Args {
    /// 入力 GPX
    input: PathBuf,
    /// 出力 GPX
    #[arg(short, long)]
    output: PathBuf,
    /// 累積標高のしきい値 (m, ヒステリシス)
    #[arg(long, default_value_t = 3.0)]
    gain_threshold: f64,
    /// DEM タイルのディスクキャッシュ先（既定: <出力と同じ階層>/.dem-cache）
    #[arg(long)]
    cache: Option<PathBuf>,
    /// 日本国外の標高データソース
    #[arg(long, value_enum, default_value_t = GlobalSource::OpenMeteo)]
    global_source: GlobalSource,
}

/// 国土地理院 標高タイルの供給元（メモリ＋ディスクキャッシュつき）。
struct GsiProvider {
    agent: ureq::Agent,
    cache_dir: PathBuf,
    /// (dataset, x, y) → Some(Grid) 取得済み / None=欠落（再取得しない）
    mem: RefCell<HashMap<TileKey, Option<Grid>>>,
    datasets: Vec<(&'static str, u32)>,
    /// 404 以外（瞬断・5xx）でリトライしても取得できなかったタイル数
    errors: RefCell<usize>,
}

impl GsiProvider {
    fn new(cache_dir: PathBuf) -> Self {
        let agent = ureq::AgentBuilder::new()
            .user_agent("gpxdem-cli/0.1")
            .build();
        GsiProvider {
            agent,
            cache_dir,
            mem: RefCell::new(HashMap::new()),
            datasets: vec![("dem5a", 15), ("dem", 14)],
            errors: RefCell::new(0),
        }
    }

    fn error_count(&self) -> usize {
        *self.errors.borrow()
    }

    /// 指定タイルを取り込み、与えられた pixel で内挿した値を返す。
    fn sample(&self, ds: &'static str, z: u32, x: u32, y: u32, px: f64, py: f64) -> Option<f64> {
        // メモリキャッシュに無ければ読み込む
        if !self.mem.borrow().contains_key(&(ds, x, y)) {
            let grid = self.load_tile(ds, z, x, y);
            self.mem.borrow_mut().insert((ds, x, y), grid);
        }
        let mem = self.mem.borrow();
        match mem.get(&(ds, x, y)).and_then(|g| g.as_ref()) {
            Some(g) => bilinear(g, px, py),
            None => None,
        }
    }

    fn load_tile(&self, ds: &'static str, z: u32, x: u32, y: u32) -> Option<Grid> {
        let disk = self.cache_dir.join(ds).join(z.to_string()).join(x.to_string());
        let file = disk.join(format!("{y}.txt"));
        if let Ok(text) = fs::read_to_string(&file) {
            return Some(Grid::parse(&text));
        }
        let url = format!("https://cyberjapandata.gsi.go.jp/xyz/{ds}/{z}/{x}/{y}.txt");
        let mut attempt = 0u32;
        loop {
            match self.agent.get(&url).call() {
                Ok(resp) => {
                    let text = resp.into_string().ok()?;
                    let _ = fs::create_dir_all(&disk);
                    let _ = fs::write(&file, &text);
                    return Some(Grid::parse(&text));
                }
                // 404 = そのデータセットに当該タイルが無い（正当な欠落）。リトライしない。
                Err(ureq::Error::Status(404, _)) => return None,
                // 瞬断・5xx 等の一時エラーは最大3回までリトライ
                Err(_) if attempt < 2 => {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(300 * attempt as u64));
                }
                // リトライ尽き → 取得失敗として計上（該当点は元標高維持）
                Err(_) => {
                    *self.errors.borrow_mut() += 1;
                    return None;
                }
            }
        }
    }
}

impl DemProvider for GsiProvider {
    fn elevation(&self, lat: f64, lon: f64) -> Option<f64> {
        for &(ds, z) in &self.datasets {
            let (gx, gy) = lonlat_frac_tile(lat, lon, z);
            let (tx, ty) = (gx.floor() as u32, gy.floor() as u32);
            let px = (gx - tx as f64) * Grid::SIZE as f64;
            let py = (gy - ty as f64) * Grid::SIZE as f64;
            if let Some(v) = self.sample(ds, z, tx, ty, px, py) {
                return Some(v);
            }
        }
        None
    }
}

/// SRTM 標高データ (.hgt) の供給元（メモリ＋ディスクキャッシュつき）。
struct SrtmProvider {
    agent: ureq::Agent,
    cache_dir: PathBuf,
    mem: RefCell<HashMap<String, Option<Grid>>>,
    errors: RefCell<usize>,
}

impl SrtmProvider {
    fn new(cache_dir: PathBuf) -> Self {
        let agent = ureq::AgentBuilder::new()
            .user_agent("gpxdem-cli/0.1")
            .build();
        SrtmProvider {
            agent,
            cache_dir,
            mem: RefCell::new(HashMap::new()),
            errors: RefCell::new(0),
        }
    }

    fn error_count(&self) -> usize {
        *self.errors.borrow()
    }

    fn load_tile(&self, name: &str, lat: f64, lon: f64) -> Option<Grid> {
        let dir = self.cache_dir.join("srtm");
        let file = dir.join(format!("{name}.hgt"));
        if let Ok(bytes) = fs::read(&file) {
            if let Ok(grid) = Grid::parse_hgt(&bytes) {
                return Some(grid);
            }
        }

        let rel_path = gpxdem_core::srtm_tile_path(lat, lon);
        let url = format!("https://s3.amazonaws.com/elevation-tiles-prod/skadi/{rel_path}");
        let mut attempt = 0u32;
        loop {
            match self.agent.get(&url).call() {
                Ok(resp) => {
                    let mut gz_bytes = Vec::new();
                    if resp.into_reader().read_to_end(&mut gz_bytes).is_err() {
                        return None;
                    }
                    let mut decoder = GzDecoder::new(&gz_bytes[..]);
                    let mut hgt_bytes = Vec::new();
                    if decoder.read_to_end(&mut hgt_bytes).is_err() {
                        return None;
                    }
                    let _ = fs::create_dir_all(&dir);
                    let _ = fs::write(&file, &hgt_bytes);
                    if let Ok(grid) = Grid::parse_hgt(&hgt_bytes) {
                        return Some(grid);
                    }
                    return None;
                }
                Err(ureq::Error::Status(404, _)) => return None,
                Err(_) if attempt < 2 => {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(300 * attempt as u64));
                }
                Err(_) => {
                    *self.errors.borrow_mut() += 1;
                    return None;
                }
            }
        }
    }
}

impl DemProvider for SrtmProvider {
    fn elevation(&self, lat: f64, lon: f64) -> Option<f64> {
        let name = gpxdem_core::srtm_tile_name(lat, lon);
        if !self.mem.borrow().contains_key(&name) {
            let grid = self.load_tile(&name, lat, lon);
            self.mem.borrow_mut().insert(name.clone(), grid);
        }
        let mem = self.mem.borrow();
        if let Some(grid) = mem.get(&name).and_then(|g| g.as_ref()) {
            let size = grid.width as f64;
            let west_lon = lon.floor();
            let north_lat = lat.floor() + 1.0;
            let px = (lon - west_lon) * (size - 1.0);
            let py = (north_lat - lat) * (size - 1.0);
            bilinear(grid, px, py)
        } else {
            None
        }
    }
}

/// 日本国内（地理院）と日本国外（SRTM / Open-Meteo）を振り分けるハイブリッド供給元。
struct HybridProvider {
    gsi: GsiProvider,
    srtm: Option<SrtmProvider>,
    open_meteo: Option<MapProvider>,
}

impl HybridProvider {
    fn new(cache_dir: PathBuf, srtm: Option<SrtmProvider>, open_meteo: Option<MapProvider>) -> Self {
        HybridProvider {
            gsi: GsiProvider::new(cache_dir),
            srtm,
            open_meteo,
        }
    }

    fn error_count(&self) -> usize {
        let srtm_err = self.srtm.as_ref().map(|s| s.error_count()).unwrap_or(0);
        self.gsi.error_count() + srtm_err
    }
}

impl DemProvider for HybridProvider {
    fn elevation(&self, lat: f64, lon: f64) -> Option<f64> {
        if is_in_japan(lat, lon) {
            self.gsi.elevation(lat, lon)
        } else if let Some(ref srtm) = self.srtm {
            srtm.elevation(lat, lon)
        } else if let Some(ref om) = self.open_meteo {
            om.elevation(lat, lon)
        } else {
            None
        }
    }
}

#[derive(serde::Serialize)]
struct OpenMeteoReq {
    latitude: Vec<f64>,
    longitude: Vec<f64>,
}

#[derive(serde::Deserialize)]
struct OpenMeteoResp {
    elevation: Vec<Option<f64>>,
}

/// Open-Meteo API から一括で標高値を取得し、MapProvider を構築する。
fn fetch_open_meteo_elevations(
    agent: &ureq::Agent,
    pts: &[(f64, f64)],
) -> Result<MapProvider, String> {
    let mut map = HashMap::new();
    let batch_size = 5000;

    let foreign_pts: Vec<&(f64, f64)> = pts
        .iter()
        .filter(|&&(lat, lon)| lat.is_finite() && lon.is_finite() && !is_in_japan(lat, lon))
        .collect();

    if foreign_pts.is_empty() {
        return Ok(MapProvider { map });
    }

    for chunk in foreign_pts.chunks(batch_size) {
        let lats: Vec<f64> = chunk.iter().map(|&&p| p.0).collect();
        let lons: Vec<f64> = chunk.iter().map(|&&p| p.1).collect();

        let req = OpenMeteoReq {
            latitude: lats,
            longitude: lons,
        };

        let resp: OpenMeteoResp = agent
            .post("https://api.open-meteo.com/v1/elevation")
            .send_json(&req)
            .map_err(|e| format!("Open-Meteo API リクエストに失敗しました: {e}"))?
            .into_json()
            .map_err(|e| format!("Open-Meteo JSONのパースに失敗しました: {e}"))?;

        for (i, &&(lat, lon)) in chunk.iter().enumerate() {
            if let Some(Some(ele)) = resp.elevation.get(i) {
                map.insert((lat.to_bits(), lon.to_bits()), *ele);
            }
        }
    }

    Ok(MapProvider { map })
}

fn main() {
    let args = Args::parse();
    let input = match fs::read_to_string(&args.input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("入力 GPX を読めません {}: {e}", args.input.display());
            std::process::exit(1);
        }
    };
    let cache_dir = args.cache.unwrap_or_else(|| {
        args.output
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join(".dem-cache")
    });

    let agent = ureq::AgentBuilder::new()
        .user_agent("gpxdem-cli/0.1")
        .build();

    let (srtm, open_meteo) = match args.global_source {
        GlobalSource::Srtm => {
            eprintln!(
                "DEM 取得中（日本国内: 国土地理院 dem5a/dem10b, 日本国外: SRTM・キャッシュ {}）…",
                cache_dir.display()
            );
            (Some(SrtmProvider::new(cache_dir.clone())), None)
        }
        GlobalSource::OpenMeteo => {
            eprintln!(
                "DEM 取得中（日本国内: 国土地理院 dem5a/dem10b, 日本国外: Open-Meteo API・キャッシュ {}）…",
                cache_dir.display()
            );
            let pts = gpxdem_core::trackpoints(&input);
            let map_provider = fetch_open_meteo_elevations(&agent, &pts)
                .map_err(|e| {
                    eprintln!("警告: Open-Meteo API からの取得に失敗しました ({e})。日本国外は元標高を維持します。");
                })
                .unwrap_or_else(|_| MapProvider { map: HashMap::new() });
            (None, Some(map_provider))
        }
    };

    let provider = HybridProvider::new(cache_dir.clone(), srtm, open_meteo);

    let res = match correct_gpx(&input, &provider, args.gain_threshold) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("補正に失敗: {e}");
            std::process::exit(1);
        }
    };

    if let Err(e) = fs::write(&args.output, &res.output) {
        eprintln!("出力に失敗 {}: {e}", args.output.display());
        std::process::exit(1);
    }

    println!("入力 : {}", args.input.display());
    println!("出力 : {}", args.output.display());
    println!(
        "点数 : {} (うち DEM 補正 {} / 欠測で元標高維持 {})",
        res.n_trkpt,
        res.n_corrected,
        res.n_trkpt - res.n_corrected
    );
    println!("距離 : {:.2} km（補正対象外・緯度経度は不変）", res.dist_km);
    println!(
        "累積登り : {:.0} m → {:.0} m  (しきい値 {:.0} m)",
        res.gain_before, res.gain_after, args.gain_threshold
    );
    println!("累積下り : {:.0} m → {:.0} m", res.loss_before, res.loss_after);
    
    match args.global_source {
        GlobalSource::Srtm => {
            println!("出典: 国土地理院（日本国内）、AWS Open Data/Mapzen Skadi SRTM（日本国外）");
        }
        GlobalSource::OpenMeteo => {
            println!("出典: 国土地理院（日本国内）、Open-Meteo / Copernicus DEM（日本国外）");
        }
    }

    let errs = provider.error_count();
    if errs > 0 {
        eprintln!(
            "警告: {errs} 件のタイル取得に失敗しました（瞬断・サーバエラー）。\
             該当範囲の点は未補正です。再実行すれば続きを取得できます（取得済みはキャッシュ再利用）。"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_hgt_srtm3_constant() {
        let size = 1201;
        let mut bytes = vec![0u8; size * size * 2];
        // Set all values to 100m (100 = 0x0064)
        for chunk in bytes.chunks_exact_mut(2) {
            chunk[0] = 0x00;
            chunk[1] = 0x64;
        }

        let grid = Grid::parse_hgt(&bytes).unwrap();
        assert_eq!(grid.width, size);
        assert_eq!(grid.height, size);
        assert_eq!(grid.vals[0], 100.0);
        assert_eq!(grid.vals[grid.vals.len() - 1], 100.0);
    }

    #[test]
    fn test_parse_hgt_void() {
        let size = 1201;
        let mut bytes = vec![0u8; size * size * 2];
        // Set all values to void -32768 (0x8000)
        for chunk in bytes.chunks_exact_mut(2) {
            chunk[0] = 0x80;
            chunk[1] = 0x00;
        }

        let grid = Grid::parse_hgt(&bytes).unwrap();
        assert!(grid.vals[0].is_nan());
    }
}
