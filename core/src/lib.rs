//! GPX の標高を DEM（地形モデル）で補正する純ロジック。
//!
//! 設計方針: ネットワーク取得（タイルの fetch）は [`DemProvider`] trait の外側に出し、
//! 計算（タイル座標・バイリニア内挿・累積標高・GPX 書き換え）はここに純粋関数として置く。
//! これにより CLI（HTTP 実装）と WASM（JS fetch 実装）で同じコアを共有できる。

use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::reader::Reader;
use quick_xml::writer::Writer;

/// 1 タイル = 行優先（row0=北端 / col0=西端）。欠測は NaN。
pub struct Grid {
    pub width: usize,
    pub height: usize,
    pub vals: Vec<f32>,
}

impl Grid {
    pub const SIZE: usize = 256;

    /// 国土地理院 標高タイル（CSV テキスト・`e`=欠測）をパースする。
    pub fn parse(text: &str) -> Grid {
        let mut vals = Vec::with_capacity(Self::SIZE * Self::SIZE);
        for line in text.lines() {
            for cell in line.split(',') {
                let c = cell.trim();
                if c.is_empty() {
                    continue;
                }
                if c == "e" {
                    vals.push(f32::NAN);
                } else {
                    vals.push(c.parse::<f32>().unwrap_or(f32::NAN));
                }
            }
        }
        Grid {
            width: Self::SIZE,
            height: Self::SIZE,
            vals,
        }
    }

    /// SRTM HGT バイナリデータをパースする。
    pub fn parse_hgt(bytes: &[u8]) -> Result<Grid, String> {
        let len = bytes.len();
        let size = match len {
            25934402 => 3601, // SRTM-1
            2884802 => 1201,  // SRTM-3
            _ => return Err(format!("Invalid HGT file size: {len} bytes")),
        };
        let mut vals = Vec::with_capacity(size * size);
        for chunk in bytes.chunks_exact(2) {
            let val = i16::from_be_bytes([chunk[0], chunk[1]]);
            if val == -32768 {
                vals.push(f32::NAN);
            } else {
                vals.push(val as f32);
            }
        }
        Ok(Grid {
            width: size,
            height: size,
            vals,
        })
    }

    #[inline]
    fn at(&self, row: i64, col: i64) -> f32 {
        let w = self.width as i64;
        let h = self.height as i64;
        if row < 0 || col < 0 || row >= h || col >= w {
            return f32::NAN;
        }
        let idx = (row * w + col) as usize;
        *self.vals.get(idx).unwrap_or(&f32::NAN)
    }
}

/// 日本国内の判定基準。
pub fn is_in_japan(lat: f64, lon: f64) -> bool {
    (20.0..=46.0).contains(&lat) && (122.0..=154.0).contains(&lon)
}

/// メモリ上のマップから座標（bit表現）で標高を引く供給元。WASM と CLI で共有。
pub struct MapProvider {
    pub map: std::collections::HashMap<(u64, u64), f64>,
}

impl MapProvider {
    pub fn new(elevations: Vec<(f64, f64, Option<f64>)>) -> Self {
        let mut map = std::collections::HashMap::new();
        for (lat, lon, ele) in elevations {
            if let Some(e) = ele {
                map.insert((lat.to_bits(), lon.to_bits()), e);
            }
        }
        MapProvider { map }
    }
}

impl DemProvider for MapProvider {
    fn elevation(&self, lat: f64, lon: f64) -> Option<f64> {
        self.map.get(&(lat.to_bits(), lon.to_bits())).copied()
    }
}

/// 座標に対する SRTM タイル名（例: "N35E137"）を得る。
pub fn srtm_tile_name(lat: f64, lon: f64) -> String {
    let lat_floor = lat.floor() as i32;
    let lon_floor = lon.floor() as i32;

    let lat_char = if lat_floor >= 0 { 'N' } else { 'S' };
    let lat_val = lat_floor.abs();

    let lon_char = if lon_floor >= 0 { 'E' } else { 'W' };
    let lon_val = lon_floor.abs();

    format!("{}{:02}{}{:03}", lat_char, lat_val, lon_char, lon_val)
}

/// 座標に対する SRTM S3 タイルパス（例: "N35/N35E137.hgt.gz"）を得る。
pub fn srtm_tile_path(lat: f64, lon: f64) -> String {
    let name = srtm_tile_name(lat, lon);
    let parent = &name[0..3];
    format!("{}/{}.hgt.gz", parent, name)
}

/// 緯度経度 → ズーム z における小数タイル座標 `(gx, gy)`（Web メルカトル）。
/// 整数部がタイル番号、小数部×256 がタイル内ピクセル。
pub fn lonlat_frac_tile(lat: f64, lon: f64, z: u32) -> (f64, f64) {
    let n = (1u64 << z) as f64;
    let gx = (lon + 180.0) / 360.0 * n;
    let lr = lat.to_radians();
    let gy = (1.0 - (lr.tan() + 1.0 / lr.cos()).ln() / std::f64::consts::PI) / 2.0 * n;
    (gx, gy)
}

/// タイル内ピクセル座標 `(px=col, py=row)`（[0, width/height)）でバイリニア内挿。
/// 近傍 4 点に NaN が混じる場合は有限値のみで加重平均し、全滅なら None。
pub fn bilinear(g: &Grid, px: f64, py: f64) -> Option<f64> {

    let x0 = px.floor();
    let y0 = py.floor();
    let fx = px - x0;
    let fy = py - y0;
    let (c0, r0) = (x0 as i64, y0 as i64);
    let samples = [
        (g.at(r0, c0), (1.0 - fx) * (1.0 - fy)),
        (g.at(r0, c0 + 1), fx * (1.0 - fy)),
        (g.at(r0 + 1, c0), (1.0 - fx) * fy),
        (g.at(r0 + 1, c0 + 1), fx * fy),
    ];
    let mut sum = 0.0;
    let mut wsum = 0.0;
    for (v, w) in samples {
        if v.is_finite() && w > 0.0 {
            sum += v as f64 * w;
            wsum += w;
        }
    }
    if wsum > 0.0 {
        return Some(sum / wsum);
    }
    // 重み付き近傍が全て欠測 → 最寄りの有限値で代用
    samples
        .iter()
        .map(|(v, _)| *v)
        .find(|v| v.is_finite())
        .map(|v| v as f64)
}

/// 各点の標高を返す供給元。ネットワーク/キャッシュの実装はここで隠蔽する。
pub trait DemProvider {
    /// 標高 (m, 海抜)。取得不能・欠測なら None。
    fn elevation(&self, lat: f64, lon: f64) -> Option<f64>;
}

/// 累積標高（gain, loss）。`thr` m 以上の変化のみ確定するヒステリシスでノイズを抑える。
pub fn cumulative(eles: &[Option<f64>], thr: f64) -> (f64, f64) {
    let mut gain = 0.0;
    let mut loss = 0.0;
    let mut last: Option<f64> = None;
    for e in eles.iter().flatten() {
        match last {
            None => last = Some(*e),
            Some(l) => {
                let d = e - l;
                if d.abs() >= thr {
                    if d > 0.0 {
                        gain += d;
                    } else {
                        loss += -d;
                    }
                    last = Some(*e);
                }
            }
        }
    }
    (gain, loss)
}

fn haversine(a: (f64, f64), b: (f64, f64)) -> f64 {
    const R: f64 = 6_371_000.0;
    let (la1, lo1, la2, lo2) = (
        a.0.to_radians(),
        a.1.to_radians(),
        b.0.to_radians(),
        b.1.to_radians(),
    );
    let dla = la2 - la1;
    let dlo = lo2 - lo1;
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * R * h.sqrt().asin()
}

fn total_dist_km(pts: &[(f64, f64)]) -> f64 {
    let mut d = 0.0;
    for w in pts.windows(2) {
        if w[0].0.is_finite() && w[1].0.is_finite() {
            d += haversine(w[0], w[1]);
        }
    }
    d / 1000.0
}

/// 補正結果（書き換え後 GPX と前後の統計、プロファイル描画用の点列）。
pub struct CorrectResult {
    pub output: String,
    pub n_trkpt: usize,
    pub n_corrected: usize,
    pub dist_km: f64,
    pub gain_before: f64,
    pub gain_after: f64,
    pub loss_before: f64,
    pub loss_after: f64,
    /// 始点からの累積距離 (m)・点ごと（標高プロファイルの x 軸）
    pub dist_m: Vec<f64>,
    /// 補正前の標高（点ごと・欠測 None）
    pub ele_before: Vec<Option<f64>>,
    /// 補正後の標高（点ごと・欠測 None）
    pub ele_after: Vec<Option<f64>>,
}

/// GPX から `<trkpt>` の緯度経度のみを抽出する（タイル算出などに使う軽量パース）。
pub fn trackpoints(gpx: &str) -> Vec<(f64, f64)> {
    let mut reader = Reader::from_str(gpx);
    let mut buf = Vec::new();
    let mut pts = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.name().as_ref() == b"trkpt" => {
                let (mut lat, mut lon) = (f64::NAN, f64::NAN);
                for a in e.attributes().flatten() {
                    let val = std::str::from_utf8(&a.value).unwrap_or("");
                    match a.key.as_ref() {
                        b"lat" => lat = val.parse().unwrap_or(f64::NAN),
                        b"lon" => lon = val.parse().unwrap_or(f64::NAN),
                        _ => {}
                    }
                }
                pts.push((lat, lon));
            }
            _ => {}
        }
    }
    pts
}

fn cumulative_dist_m(pts: &[(f64, f64)]) -> Vec<f64> {
    let mut out = Vec::with_capacity(pts.len());
    let mut acc = 0.0;
    for (i, p) in pts.iter().enumerate() {
        if i > 0 && pts[i - 1].0.is_finite() && p.0.is_finite() {
            acc += haversine(pts[i - 1], *p);
        }
        out.push(acc);
    }
    out
}

/// 出力先（trkpt バッファ中はそちら、そうでなければメイン出力）へイベントを書く。
fn write_ev(
    out: &mut Writer<Vec<u8>>,
    tbuf: &mut Option<Writer<Vec<u8>>>,
    ev: Event,
) -> Result<(), String> {
    let w: &mut Writer<Vec<u8>> = match tbuf.as_mut() {
        Some(t) => t,
        None => out,
    };
    w.write_event(ev).map_err(|x| x.to_string())
}

/// trkpt 文字列 `s`（`<trkpt …>…</trkpt>`）の `<ele>…</ele>` を開始タグ直後（先頭子要素）へ移す。
/// 既に先頭（開始タグとの間が空白だけ）なら何もしない。`open_end` は開始タグ末尾 `>` の次の位置。
/// `<ele>` 直前の空白も一緒に移し、元位置に空行を残さない。
fn move_ele_first(s: &mut String, open_end: usize) {
    let Some(estart_rel) = s[open_end..].find("<ele>") else {
        return;
    };
    let estart = open_end + estart_rel;
    if s[open_end..estart].trim().is_empty() {
        return; // 既に先頭子要素
    }
    let Some(eend_rel) = s[estart..].find("</ele>") else {
        return;
    };
    let eend = estart + eend_rel + "</ele>".len();
    let bytes = s.as_bytes();
    let mut ws = estart;
    while ws > open_end && matches!(bytes[ws - 1], b' ' | b'\n' | b'\t' | b'\r') {
        ws -= 1;
    }
    let chunk = s[ws..eend].to_string();
    s.replace_range(ws..eend, "");
    s.insert_str(open_end, &chunk);
}

/// GPX 文字列の `<trkpt>` の標高を DEM 標高へ補正する（他要素・拡張・`<wpt>` は不変）。
/// 既存の `<ele>` は置換し、`<ele>` が無い点は**先頭子要素**として挿入する（GPX 1.1 の要素順を満たす）。
/// `provider` が None を返した点は元の標高を維持する（無ければ無いまま）。
pub fn correct_gpx(
    input: &str,
    provider: &dyn DemProvider,
    gain_thr: f64,
) -> Result<CorrectResult, String> {
    let mut reader = Reader::from_str(input);
    let mut out = Writer::new(Vec::new());
    let mut buf = Vec::new();

    let mut stack: Vec<Vec<u8>> = Vec::new();
    // trkpt は1点ぶんをバッファし、終了時に「ele が無く DEM があれば先頭に挿入」する。
    let mut tbuf: Option<Writer<Vec<u8>>> = None;
    let mut cur_dem: Option<f64> = None;
    let mut cur_orig: Option<f64> = None;
    let mut ele_seen = false;
    let mut in_ele = false;
    let mut in_time = false;
    let mut metadata_seen = false;
    let mut first_time: Option<String> = None;

    let mut orig_eles: Vec<Option<f64>> = Vec::new();
    let mut corr_eles: Vec<Option<f64>> = Vec::new();
    let mut pts: Vec<(f64, f64)> = Vec::new();
    let mut n_corrected = 0usize;

    loop {
        buf.clear();
        let ev = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("XML parse error: {e}"))?;
        match ev {
            Event::Eof => break,
            Event::Start(e) => {
                let name = e.name().as_ref().to_vec();
                if name == b"trkpt" {
                    let (mut lat, mut lon) = (f64::NAN, f64::NAN);
                    for a in e.attributes() {
                        let a = a.map_err(|x| x.to_string())?;
                        let val = std::str::from_utf8(&a.value).unwrap_or("");
                        match a.key.as_ref() {
                            b"lat" => lat = val.parse().unwrap_or(f64::NAN),
                            b"lon" => lon = val.parse().unwrap_or(f64::NAN),
                            _ => {}
                        }
                    }
                    pts.push((lat, lon));
                    cur_dem = if lat.is_finite() && lon.is_finite() {
                        provider.elevation(lat, lon)
                    } else {
                        None
                    };
                    cur_orig = None;
                    ele_seen = false;
                    let mut tw = Writer::new(Vec::new());
                    tw.write_event(Event::Start(e)).map_err(|x| x.to_string())?;
                    tbuf = Some(tw);
                    stack.push(name);
                    continue;
                }
                if name == b"metadata" {
                    metadata_seen = true;
                }
                let parent_is_trkpt =
                    stack.last().map(|n| n.as_slice()) == Some(b"trkpt".as_ref());
                if name == b"ele" && tbuf.is_some() && parent_is_trkpt {
                    in_ele = true;
                    ele_seen = true;
                }
                if name == b"time" && tbuf.is_some() && parent_is_trkpt {
                    in_time = true;
                }
                stack.push(name);
                write_ev(&mut out, &mut tbuf, Event::Start(e))?;
            }
            Event::End(e) => {
                let name = e.name().as_ref().to_vec();
                stack.pop();
                if name == b"ele" {
                    in_ele = false;
                }
                if name == b"time" {
                    in_time = false;
                }
                if name == b"trkpt" {
                    if let Some(mut tw) = tbuf.take() {
                        tw.write_event(Event::End(e)).map_err(|x| x.to_string())?;
                        let mut s =
                            String::from_utf8(tw.into_inner()).map_err(|x| x.to_string())?;
                        if let Some(open_end) = s.find('>').map(|i| i + 1) {
                            if ele_seen {
                                // 既存 ele を先頭子要素へ（time→ele を ele→time に正規化）
                                move_ele_first(&mut s, open_end);
                            } else if let Some(d) = cur_dem {
                                // ele が無く DEM があれば先頭子要素として挿入
                                s.insert_str(open_end, &format!("<ele>{d:.1}</ele>"));
                                n_corrected += 1;
                            }
                        }
                        out.get_mut().extend_from_slice(s.as_bytes());
                    }
                    orig_eles.push(cur_orig);
                    corr_eles.push(cur_dem.or(cur_orig));
                    cur_dem = None;
                    continue;
                }
                write_ev(&mut out, &mut tbuf, Event::End(e))?;
            }
            Event::Text(e) => {
                if in_ele {
                    let raw = e.unescape().map_err(|x| x.to_string())?.into_owned();
                    cur_orig = raw.trim().parse::<f64>().ok();
                    if let Some(d) = cur_dem {
                        let s = format!("{d:.1}");
                        write_ev(&mut out, &mut tbuf, Event::Text(BytesText::new(&s)))?;
                        n_corrected += 1;
                    } else {
                        write_ev(&mut out, &mut tbuf, Event::Text(e))?;
                    }
                } else {
                    if in_time && first_time.is_none() {
                        let raw = e.unescape().map_err(|x| x.to_string())?.into_owned();
                        let t = raw.trim();
                        if !t.is_empty() {
                            first_time = Some(t.to_string());
                        }
                    }
                    write_ev(&mut out, &mut tbuf, Event::Text(e))?;
                }
            }
            Event::Empty(e) => {
                let name = e.name().as_ref().to_vec();
                if name == b"metadata" {
                    metadata_seen = true;
                }
                if name == b"trkpt" {
                    // 自己終了 trkpt（子なし）: DEM があれば <ele> を入れて非空に展開する
                    let (mut lat, mut lon) = (f64::NAN, f64::NAN);
                    for a in e.attributes() {
                        let a = a.map_err(|x| x.to_string())?;
                        let val = std::str::from_utf8(&a.value).unwrap_or("");
                        match a.key.as_ref() {
                            b"lat" => lat = val.parse().unwrap_or(f64::NAN),
                            b"lon" => lon = val.parse().unwrap_or(f64::NAN),
                            _ => {}
                        }
                    }
                    pts.push((lat, lon));
                    let dem = if lat.is_finite() && lon.is_finite() {
                        provider.elevation(lat, lon)
                    } else {
                        None
                    };
                    if let Some(d) = dem {
                        out.write_event(Event::Start(e)).map_err(|x| x.to_string())?;
                        out.write_event(Event::Start(BytesStart::new("ele")))
                            .map_err(|x| x.to_string())?;
                        out.write_event(Event::Text(BytesText::new(&format!("{d:.1}"))))
                            .map_err(|x| x.to_string())?;
                        out.write_event(Event::End(BytesEnd::new("ele")))
                            .map_err(|x| x.to_string())?;
                        out.write_event(Event::End(BytesEnd::new("trkpt")))
                            .map_err(|x| x.to_string())?;
                        n_corrected += 1;
                    } else {
                        out.write_event(Event::Empty(e)).map_err(|x| x.to_string())?;
                    }
                    orig_eles.push(None);
                    corr_eles.push(dem);
                } else if name == b"ele"
                    && tbuf.is_some()
                    && stack.last().map(|n| n.as_slice()) == Some(b"trkpt".as_ref())
                {
                    // 空 <ele/>（trkpt 内）: 二重挿入を防ぐため ele_seen を立て、DEM があれば値を入れる
                    ele_seen = true;
                    if let Some(d) = cur_dem {
                        write_ev(&mut out, &mut tbuf, Event::Start(BytesStart::new("ele")))?;
                        write_ev(
                            &mut out,
                            &mut tbuf,
                            Event::Text(BytesText::new(&format!("{d:.1}"))),
                        )?;
                        write_ev(&mut out, &mut tbuf, Event::End(BytesEnd::new("ele")))?;
                        n_corrected += 1;
                    } else {
                        write_ev(&mut out, &mut tbuf, Event::Empty(e))?;
                    }
                } else {
                    write_ev(&mut out, &mut tbuf, Event::Empty(e))?;
                }
            }
            other => {
                write_ev(&mut out, &mut tbuf, other)?;
            }
        }
    }

    let mut output = String::from_utf8(out.into_inner()).map_err(|x| x.to_string())?;
    // metadata が無いファイルには、先頭 trkpt の時刻で <metadata><time> を補完する
    // （metadata は GPX 1.1 で trk/wpt より前＝gpx 開始タグ直後に置く）。既存 metadata は触らない。
    if !metadata_seen {
        if let Some(t) = &first_time {
            if let Some(gpx_pos) = output.find("<gpx") {
                if let Some(rel) = output[gpx_pos..].find('>') {
                    let at = gpx_pos + rel + 1;
                    output.insert_str(at, &format!("\n<metadata><time>{t}</time></metadata>"));
                }
            }
        }
    }
    let (gb, lb) = cumulative(&orig_eles, gain_thr);
    let (ga, la) = cumulative(&corr_eles, gain_thr);
    Ok(CorrectResult {
        output,
        n_trkpt: pts.len(),
        n_corrected,
        dist_km: total_dist_km(&pts),
        gain_before: gb,
        gain_after: ga,
        loss_before: lb,
        loss_after: la,
        dist_m: cumulative_dist_m(&pts),
        ele_before: orig_eles,
        ele_after: corr_eles,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_coords_known() {
        // 緯度経度 → z14 タイル（鳩吹山付近）
        let (gx, gy) = lonlat_frac_tile(35.4180, 137.0066, 14);
        assert_eq!(gx.floor() as u32, 14427);
        assert_eq!(gy.floor() as u32, 6466);
    }

    #[test]
    fn bilinear_constant() {
        let g = Grid {
            width: 256,
            height: 256,
            vals: vec![10.0; 256 * 256],
        };
        assert!((bilinear(&g, 100.5, 50.2).unwrap() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn bilinear_skips_nan() {
        let mut g = Grid {
            width: 256,
            height: 256,
            vals: vec![5.0; 256 * 256],
        };
        g.vals[0] = f32::NAN; // (row0,col0)
        // 角(0,0)ちょうどでも残り近傍 5.0 で代用される
        let v = bilinear(&g, 0.0, 0.0).unwrap();
        assert!((v - 5.0).abs() < 1e-9);
    }

    struct ConstProv(Option<f64>);
    impl DemProvider for ConstProv {
        fn elevation(&self, _lat: f64, _lon: f64) -> Option<f64> {
            self.0
        }
    }

    #[test]
    fn correct_replaces_and_inserts_ele() {
        // 1点目は ele あり（置換）、2点目は ele 無し（挿入されるべき）。
        let gpx = "<gpx><trk><trkseg>\
<trkpt lat=\"35.0\" lon=\"137.0\"><ele>99.9</ele><time>t1</time></trkpt>\
<trkpt lat=\"35.1\" lon=\"137.1\"><time>t2</time></trkpt>\
</trkseg></trk></gpx>";
        let r = correct_gpx(gpx, &ConstProv(Some(100.0)), 3.0).unwrap();
        assert_eq!(r.n_trkpt, 2);
        assert_eq!(r.n_corrected, 2); // 置換1 ＋ 挿入1
        // 既存 ele は置換され、無い点には ele が挿入される
        assert_eq!(r.output.matches("<ele>100.0</ele>").count(), 2);
        assert!(!r.output.contains("99.9"));
        // 挿入は trkpt 開始直後（time より前＝先頭子要素）
        assert!(r.output.contains("lon=\"137.1\"><ele>100.0</ele><time>t2"));
    }

    #[test]
    fn correct_handles_empty_ele_and_self_closing_trkpt() {
        // 空 <ele/> は二重化せず1つだけ補正値になる。自己終了 <trkpt/> は ele 付きに展開される。
        let gpx = "<gpx><trk><trkseg>\
<trkpt lat=\"35.0\" lon=\"137.0\"><ele/><time>t1</time></trkpt>\
<trkpt lat=\"35.1\" lon=\"137.1\"/>\
</trkseg></trk></gpx>";
        let r = correct_gpx(gpx, &ConstProv(Some(100.0)), 3.0).unwrap();
        assert_eq!(r.n_trkpt, 2);
        assert_eq!(r.n_corrected, 2);
        assert_eq!(r.output.matches("<ele>").count(), 2); // 二重化していない
        assert_eq!(r.output.matches("<ele>100.0</ele>").count(), 2);
        // 自己終了 trkpt が展開されている
        assert!(r.output.contains("lon=\"137.1\"><ele>100.0</ele></trkpt>"));
    }

    #[test]
    fn correct_keeps_original_when_dem_missing() {
        // DEM が None の点: ele ありは元のまま、ele 無しは無いまま（挿入しない）。
        let gpx = "<gpx><trk><trkseg>\
<trkpt lat=\"35.0\" lon=\"137.0\"><ele>50.0</ele><time>t1</time></trkpt>\
<trkpt lat=\"35.1\" lon=\"137.1\"><time>t2</time></trkpt>\
</trkseg></trk></gpx>";
        let r = correct_gpx(gpx, &ConstProv(None), 3.0).unwrap();
        assert_eq!(r.n_corrected, 0);
        assert!(r.output.contains("<ele>50.0</ele>"));
        assert!(r.output.contains("lon=\"137.1\"><time>t2")); // 挿入されない
    }

    #[test]
    fn normalizes_order_and_adds_metadata() {
        // 前身アプリ風: time→ele 順・metadata 無し
        let gpx = "<gpx creator=\"x\"><trk><trkseg>\
<trkpt lat=\"35.0\" lon=\"137.0\"><time>2026-01-01T00:00:00Z</time><ele>50.0</ele></trkpt>\
</trkseg></trk></gpx>";
        let r = correct_gpx(gpx, &ConstProv(Some(100.0)), 3.0).unwrap();
        // ele が time より前（先頭子要素）に正規化される
        let tp = r.output.split("<trkpt").nth(1).unwrap();
        assert!(tp.find("<ele>").unwrap() < tp.find("<time>").unwrap());
        assert!(r.output.contains("<ele>100.0</ele>"));
        // metadata>time が trk より前に補完される
        let mpos = r.output.find("<metadata>").expect("metadata added");
        assert!(mpos < r.output.find("<trk>").unwrap());
        assert!(r.output.contains("<metadata><time>2026-01-01T00:00:00Z</time></metadata>"));
    }

    #[test]
    fn keeps_existing_metadata_and_ele_first() {
        let gpx = "<gpx creator=\"x\"><metadata><time>T0</time></metadata><trk><trkseg>\
<trkpt lat=\"35.0\" lon=\"137.0\"><ele>10.0</ele><time>T1</time></trkpt>\
</trkseg></trk></gpx>";
        let r = correct_gpx(gpx, &ConstProv(Some(100.0)), 3.0).unwrap();
        assert_eq!(r.output.matches("<metadata>").count(), 1); // 二重化しない
        let tp = r.output.split("<trkpt").nth(1).unwrap();
        assert!(tp.find("<ele>").unwrap() < tp.find("<time>").unwrap()); // ele 先頭のまま
        assert!(r.output.contains("<ele>100.0</ele>"));
    }

    #[test]
    fn cumulative_hysteresis() {
        // 0→1→0→4→2→6（thr=3）: +4 と +? のみ確定。1,0,2 の揺れは無視。
        let eles = [0.0, 1.0, 0.0, 4.0, 2.0, 6.0].map(Some);
        let (g, _l) = cumulative(&eles, 3.0);
        // 0→4(=+4 確定) → 6(差2<3 で無視) ... last は 4 のまま、6-4=2<3 → gain=4
        assert!((g - 4.0).abs() < 1e-9);
    }

    #[test]
    fn test_is_in_japan() {
        assert!(is_in_japan(35.0, 135.0)); // 本州
        assert!(is_in_japan(20.5, 122.5)); // 南端付近
        assert!(is_in_japan(45.5, 145.0)); // 北海道
        assert!(!is_in_japan(51.0, 0.0));   // イギリス
        assert!(!is_in_japan(-23.0, -46.0)); // 南米
    }

    #[test]
    fn test_srtm_naming() {
        assert_eq!(srtm_tile_name(35.4180, 137.0066), "N35E137");
        assert_eq!(srtm_tile_path(35.4180, 137.0066), "N35/N35E137.hgt.gz");

        assert_eq!(srtm_tile_name(-23.5, -46.6), "S24W047");
        assert_eq!(srtm_tile_path(-23.5, -46.6), "S24/S24W047.hgt.gz");
    }
}
