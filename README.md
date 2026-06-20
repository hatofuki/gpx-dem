# gpx-dem — GPX 標高の DEM 補正

GPS で記録した GPX の標高（`<ele>`）を、**地形モデル（DEM）にスナップして引き直す**ツール群。
GPS の生標高は縦ノイズが大きく、密に記録するほど累積標高が過大になりがち（実測例: ノイズの多い端末で
累積登り 982m、地形的には ~500m）。DEM 補正で**端末の GPS 品質に依存しない**累積標高にする。

距離（緯度経度）は補正しない。**標高だけ**を DEM で置き換える。

## 構成（共有コア）
DEM 補正ロジックは Rust の 1 つのコアに集約し、CLI とブラウザ（WASM）で共有する。

| ディレクトリ | 役割 | 状態 |
|---|---|---|
| `core/` | 純ロジック（タイル座標・バイリニア内挿・累積標高・GPX 書換）。IO 非依存・単体テスト対象 | ✅ |
| `cli/` | `dem-fix` コマンド（国土地理院 DEM を HTTP 取得・ディスクキャッシュ） | ✅ |
| `wasm/` | core の WASM バインディング（`needed_tiles`/`correct`・JS が fetch を担当） | ✅ |
| `web/` | React + WASM の Web アプリ（GPX 投入→補正→DL・標高プロファイル表示・クライアントのみ） | ✅ |

## CLI

### CLI のビルド

```sh
cargo build -p gpxdem-cli --release
```

生成されるバイナリは `target/release/dem-fix`。

### CLI の使い方

```sh
cargo run -p gpxdem-cli -- <in.gpx> -o <out.gpx>
# 例
cargo run -p gpxdem-cli -- track.gpx -o track-dem.gpx

# オプション指定で SRTM 方式（オフライン対応・キャッシュ優先）にする場合
cargo run -p gpxdem-cli -- track.gpx -o track-dem.gpx --global-source srtm

# release build 済みの場合
./target/release/dem-fix track.gpx -o track-dem.gpx
```
- 日本国内は **dem5a（5m, z15）を優先し、無ければ dem（10m, z14）にフォールバック**します。
- 日本国外はデフォルトで **Open-Meteo API (Copernicus DEM 30m)** を利用して一括スナップします。
  `--global-source srtm` オプションを指定した場合は、**SRTM-1 (30m)** のローカルキャッシュ方式に切り替わります。
- DEM データは `<出力先>/.dem-cache`（`--cache` で変更可）にキャッシュされます。
  - 日本国内（地理院タイル）: `.txt` テキストファイルとしてキャッシュ。
  - 日本国外（SRTM HGT）: `--global-source srtm` 使用時、`.dem-cache/srtm` 内に非圧縮 `.hgt` バイナリとしてキャッシュ。
- 補正されるのは `<trkpt>` の標高のみ。`<wpt>`・時刻・緯度経度・その他の値は不変。
  既存の `<ele>` は置換し、**`<ele>` が無い点は DEM 標高を挿入**。
- **`<metadata>` が無いファイルには `<metadata><time>`（先頭点の時刻）を補完**する（既存 metadata は不変・二重化しない）。
  `<trk><name>` は補完しない。
- DEM が取得できない点（範囲外・海面の欠測など）は元の標高を維持（無ければ無いまま）。

実測（同じ GPS ロガーの同一山行 GPX）:
| 端末 | 累積登り 補正前→後 |
|---|---|
| OPPO A55s（GPS ノイズ大） | 982 m → **505 m** |
| Pixel 7 Pro（GPS 良好） | 504 m → **514 m** |

→ ノイズの多い端末の過大値が是正され、端末に依らず ~500m 域に揃う。

## Web アプリ

ブラウザ内で完結（GPX をサーバに送らない）。core を WASM 化し、DEM タイルは JS が直接 fetch
（GSI タイルは CORS 許可 `access-control-allow-origin: *` を確認済み）。

**デプロイ済み環境**: [hatofuki.com/apps/gpx-dem](https://www.hatofuki.com/apps/gpx-dem) でそのまま使用できる（インストール不要）。

### Web アプリのビルド

```sh
# 1) WASM を生成（web/src/wasm-pkg へ出力）
cd wasm && wasm-pack build --release --target web --out-dir ../web/src/wasm-pkg
#    ※ wasm-opt が無い環境では --release の代わりに --dev でも可
# 2) web を起動 / ビルド
cd ../web && npm install
npm run dev      # 開発
npm run build    # 静的成果物 → web/dist
```
`web/src/wasm-pkg`（生成物）と `node_modules` は git 管理外。git clone 後は上記手順で生成する。

Cloudflare Pages へ手動デプロイする場合は [docs/cloudflare-pages-deploy.md](docs/cloudflare-pages-deploy.md) を参照。

### Web アプリの使い方

ブラウザで Web アプリを開き、GPX ファイルをドロップまたは選択する。
アプリの動作は、DEM タイルを取得して標高を補正し、結果の統計と標高プロファイルを表示する。
補正後の GPX は「補正後 GPX をダウンロード」から保存できる。

## DEM データ・出典
本プロジェクトは、座標位置に応じて以下のデータソースを切り替えて使用します。

*   **日本国内**: **国土地理院** 標高タイル（dem5a 5mメッシュ優先、dem 10mメッシュフォールバック）
*   **日本国外 (Web アプリ)**: **Copernicus DEM GLO-30** (Open-Meteo API 経由で取得)
*   **日本国外 (CLI ツール)**: **Mapzen Skadi SRTM-1** (30m 解像度、AWS S3 パブリックデータより取得・解凍キャッシュ)

データソースの仕様、国内外の判定フロー、および Web アプリと CLI の実運用における使い分けの詳細については、[docs/dem-sources-guide.md](docs/dem-sources-guide.md) を参照してください。

出力・表示には出典「**国土地理院**」および「**Open-Meteo**」または「**AWS Open Data/Mapzen Skadi SRTM**」の表記が必要です。
