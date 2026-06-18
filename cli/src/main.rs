//! `dem-fix` — GPX の標高を国土地理院 DEM で補正する CLI。
//!
//! 例: `dem-fix in.gpx -o out.gpx`
//! DEM は dem5a(5m, z15) を優先し、無ければ dem(10m=DEM10B, z14) にフォールバック。
//! 出典: 国土地理院（https://maps.gsi.go.jp/development/ichiran.html）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use clap::Parser;
use gpxdem_core::{bilinear, correct_gpx, lonlat_frac_tile, DemProvider, Grid};

type TileKey = (&'static str, u32, u32);

#[derive(Parser)]
#[command(name = "dem-fix", about = "GPX の標高を国土地理院 DEM で補正する")]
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

    let provider = GsiProvider::new(cache_dir.clone());
    eprintln!("DEM 取得中（国土地理院 dem5a→dem10b・キャッシュ {}）…", cache_dir.display());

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
    println!("出典: 国土地理院（標高タイル dem5a / dem10b）");

    let errs = provider.error_count();
    if errs > 0 {
        eprintln!(
            "警告: {errs} 件のタイル取得に失敗しました（瞬断・サーバエラー）。\
             該当範囲の点は未補正です。再実行すれば続きを取得できます（取得済みはキャッシュ再利用）。"
        );
    }
}
