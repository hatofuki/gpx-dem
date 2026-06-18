# Cloudflare Pages 手動デプロイ手順

デプロイの一例として、React + Vite の静的サイトとしてビルドし、Cloudflare Pages の Direct Upload で手動デプロイする手順を示す。
Git 連携は使わない。

## 前提

- Rust / Cargo が使えること。
- `wasm-pack` が使えること。
- Node.js / npm が使えること。
- Cloudflare アカウントで Pages プロジェクトを作成できること。

`web/src/wasm-pkg` は生成物で git 管理外のため、デプロイ前に必ず WASM を生成する。

## ビルド

リポジトリルートから実行する。

```sh
cd wasm
wasm-pack build --release --target web --out-dir ../web/src/wasm-pkg

cd ../web
npm ci
npm run build
```

成果物は `web/dist` に出力される。

`wasm-opt` が無い環境で `wasm-pack build --release` が失敗する場合は、まず `wasm-pack build --dev --target web --out-dir ../web/src/wasm-pkg` で動作確認する。
公開用には、できれば `wasm-opt` を入れて `--release` でビルドする。

## ローカル確認

```sh
cd web
npm run preview
```

表示された URL を開き、GPX ファイルを投入して以下を確認する。

- 初回表示で画面が崩れていない。
- `.wasm` の読み込みエラーが出ていない。
- DEM タイル取得が進む。
- 補正後 GPX をダウンロードできる。

## デプロイ方法

### Dashboard からアップロード

1. Cloudflare Dashboard で `Workers & Pages` を開く。
2. `Create application` から Pages の Direct Upload を選ぶ。
3. プロジェクト名を入力する。
4. `web/dist` フォルダをアップロードする。
5. デプロイ完了後、発行された `*.pages.dev` の URL を開いて動作確認する。

既存プロジェクトへ再デプロイする場合は、その Pages プロジェクトから新しい deployment を作成し、同じく `web/dist` をアップロードする。

### Wrangler からアップロード

Dashboard ではなく CLI で上げる場合は、ビルド後に次を実行する。

```sh
cd web
npx wrangler pages deploy dist
```

初回はログイン、プロジェクト名、production branch の入力を求められる。

## 注意点

- アップロード対象は `web/dist`。`web/` 全体やリポジトリルートをアップロードしない。
- Direct Upload のプロジェクトは、あとから Git 連携プロジェクトへ切り替えられない。Git 連携が必要になった場合は別プロジェクトを作る。
- Dashboard の drag and drop はフォルダまたは zip をアップロードできる。Wrangler はフォルダを指定する。
- このアプリは Pages Functions を使わない。すべてブラウザ内で処理し、DEM タイルはブラウザから国土地理院へ直接 fetch する。
- DEM タイル取得先の CORS や可用性に依存する。Cloudflare 側に DEM タイルのキャッシュやプロキシは置いていない。
- 日本国外や DEM 欠測地点では補正できない点があり、その場合は元の標高を維持する。
- `vite.config.ts` の `base: "./"` により、`*.pages.dev` やカスタムドメインのどちらでも相対パスで asset を読める。
- ビルド後の `.wasm` は `web/dist/assets/` に含まれる。デプロイ後に画面が起動しない場合は、ブラウザ DevTools で `.wasm` の 404 や MIME type エラーを確認する。
- 出典表記「国土地理院」は画面フッターにある。表示を消す場合は、別の場所で出典を明示する。

## リリース前チェックリスト

- `wasm-pack build --release --target web --out-dir ../web/src/wasm-pkg` が成功した。
- `npm ci` が成功した。
- `npm run build` が成功した。
- `web/dist/assets/` に `.wasm` が含まれている。
- `npm run preview` で GPX 補正とダウンロードを確認した。
- `web/dist` を Cloudflare Pages にアップロードした。
- デプロイ先 URL で `.wasm` 読み込み、DEM タイル取得、GPX ダウンロードを確認した。
