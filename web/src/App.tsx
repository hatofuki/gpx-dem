import { useEffect, useRef, useState } from "react";
import init, { needed_tiles, correct } from "./wasm-pkg/gpxdem_wasm.js";

type TileReq = { ds: string; z: number; x: number; y: number; url: string };
type Result = {
  output: string;
  n_trkpt: number;
  n_corrected: number;
  dist_km: number;
  gain_before: number;
  gain_after: number;
  loss_before: number;
  loss_after: number;
  dist_m: number[];
  ele_before: (number | null)[];
  ele_after: (number | null)[];
};

let wasmReady: Promise<unknown> | null = null;
function ensureWasm() {
  if (!wasmReady) wasmReady = init();
  return wasmReady;
}

const GAIN_THRESHOLD = 3.0;
const FETCH_CONCURRENCY = 6;

export default function App() {
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("");
  const [res, setRes] = useState<Result | null>(null);
  const [fileName, setFileName] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);
  const busyRef = useRef(false);

  // ドロップ領域外にファイルをドロップしてもブラウザが開いて遷移しないよう、
  // window 全体で dragover/drop の既定動作を抑止する（領域内のドロップは別途処理）。
  useEffect(() => {
    const prevent = (e: DragEvent) => e.preventDefault();
    window.addEventListener("dragover", prevent);
    window.addEventListener("drop", prevent);
    return () => {
      window.removeEventListener("dragover", prevent);
      window.removeEventListener("drop", prevent);
    };
  }, []);

  async function handleFile(file: File) {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setRes(null);
    setFileName(file.name);
    setStatus("読み込み中…");
    try {
      await ensureWasm();
      const gpx = await file.text();
      const reqs = needed_tiles(gpx) as TileReq[];
      const tiles: { ds: string; x: number; y: number; text: string }[] = [];
      let done = 0;
      setStatus(`DEM タイル取得中… (0/${reqs.length})`);
      for (let i = 0; i < reqs.length; i += FETCH_CONCURRENCY) {
        const batch = reqs.slice(i, i + FETCH_CONCURRENCY);
        const got = await Promise.all(
          batch.map(async (r) => {
            try {
              const resp = await fetch(r.url);
              if (!resp.ok) return null; // dem5a 欠落タイル等は 404 → スキップ
              return { ds: r.ds, x: r.x, y: r.y, text: await resp.text() };
            } catch {
              return null;
            }
          }),
        );
        for (const g of got) if (g) tiles.push(g);
        done += batch.length;
        setStatus(`DEM タイル取得中… (${Math.min(done, reqs.length)}/${reqs.length})`);
      }
      setStatus("標高を補正中…");
      const out = correct(gpx, tiles, GAIN_THRESHOLD) as Result;
      setRes(out);
      setStatus("");
    } catch (e) {
      setStatus("エラー: " + (e as Error).message);
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  }

  function download() {
    if (!res) return;
    const blob = new Blob([res.output], { type: "application/gpx+xml" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = fileName.replace(/\.gpx$/i, "") + "-dem.gpx";
    a.click();
    URL.revokeObjectURL(a.href);
  }

  return (
    <div style={{ maxWidth: 820, margin: "0 auto", padding: 20, fontFamily: "system-ui, sans-serif", color: "#222" }}>
      <h1 style={{ fontSize: 22 }}>GPX 標高 DEM 補正</h1>

      <div
        onDragOver={(e) => e.preventDefault()}
        onDrop={(e) => {
          e.preventDefault();
          const f = e.dataTransfer.files?.[0];
          if (f) handleFile(f);
        }}
        onClick={() => inputRef.current?.click()}
        style={{
          border: "2px dashed #9ab", borderRadius: 10, padding: 28, textAlign: "center",
          cursor: "pointer", background: busy ? "#f3f5f7" : "#fafcff",
        }}
      >
        <input
          ref={inputRef} type="file" accept=".gpx" style={{ display: "none" }}
          onChange={(e) => { const f = e.target.files?.[0]; if (f) handleFile(f); }}
        />
        <div style={{ fontSize: 18 }}>
          {busy ? "処理中…" : "GPX ファイルをドロップ、またはクリックして選択"}
        </div>
        {status && <div style={{ marginTop: 8, color: "#36c", fontSize: 13 }}>{status}</div>}
      </div>

      {!res && (
        <section style={{ marginTop: 18, color: "#555", lineHeight: 1.7, fontSize: 16 }}>
          <h2 style={{ fontSize: 18, color: "#333", margin: "0 0 8px" }}>説明</h2>
          <p style={{ margin: "0 0 10px" }}>
            GPS で取得した生標高は、端末の GPS 品質が良くない場合に縦ノイズが大きくなり、累積標高が過大になりがちです。
          </p>
          <p style={{ margin: "0 0 10px" }}>
            本アプリは、GPX ファイルの標高を DEM 補正し、端末の GPS 品質に依存しない海抜データとして保存します。
          </p>
          <p style={{ margin: "0 0 10px" }}>
            ソースコードは <a href="https://github.com/hatofuki/gpx-dem">https://github.com/hatofuki/gpx-dem</a> にあります。
          </p>
          <p style={{ margin: 0 }}>
            ※ 標高に楕円体高が入っている GPX も海抜で上書きされます。標高以外の値は上書きしません。<br />
            ※ すべてブラウザ内で処理し、GPX をサーバへ送信しません。
          </p>
        </section>
      )}

      {res && (
        <div style={{ marginTop: 20 }}>
          <h2 style={{ fontSize: 18 }}>結果: {fileName}</h2>
          {res.n_corrected === 0 && (
            <div style={{ background: "#fff4e5", border: "1px solid #ffd8a8", borderRadius: 8, padding: "10px 12px", fontSize: 16, color: "#8a5a00", marginBottom: 10 }}>
              DEM を取得できませんでした（通信不可・日本国外の可能性）。標高は変更されていません。
            </div>
          )}
          <table style={{ borderCollapse: "collapse", fontSize: 16 }}>
            <tbody>
              <Row k="点数" v={`${res.n_trkpt}（DEM補正 ${res.n_corrected} / 欠測維持 ${res.n_trkpt - res.n_corrected}）`} />
              <Row k="距離（不変）" v={`${res.dist_km.toFixed(2)} km`} />
              <Row k="累積登り" v={`${res.gain_before.toFixed(0)} m → ${res.gain_after.toFixed(0)} m`} hi />
              <Row k="累積下り" v={`${res.loss_before.toFixed(0)} m → ${res.loss_after.toFixed(0)} m`} />
            </tbody>
          </table>

          <div style={{ marginTop: 14 }}>
            <Profile dist={res.dist_m} before={res.ele_before} after={res.ele_after} />
            <div style={{ fontSize: 16, color: "#666", marginTop: 4 }}>
              <span style={{ color: "#bbb" }}>━</span> 補正前（GPS）
              <span style={{ color: "#1976d2" }}>━</span> 補正後（DEM）　／　横=距離・縦=標高
            </div>
          </div>

          <button
            onClick={download}
            style={{ marginTop: 16, padding: "10px 18px", fontSize: 16, borderRadius: 8, border: "none", background: "#1976d2", color: "#fff", cursor: "pointer" }}
          >
            補正後 GPX をダウンロード
          </button>
        </div>
      )}

      <footer style={{ marginTop: 30, paddingTop: 12, borderTop: "1px solid #eee", fontSize: 16, color: "#777", display: "flex", justifyContent: "space-between", gap: 12, flexWrap: "wrap" }}>
        <span>
          標高データ出典: <a href="https://maps.gsi.go.jp/development/ichiran.html" target="_blank" rel="noreferrer">国土地理院</a>
          （標高タイル dem5a / dem10b）。日本国内のみ対応。
        </span>
        <span>gpx-dev v{__APP_VERSION__}</span>
      </footer>
    </div>
  );
}

function Row({ k, v, hi }: { k: string; v: string; hi?: boolean }) {
  return (
    <tr>
      <td style={{ padding: "4px 14px 4px 0", color: "#666" }}>{k}</td>
      <td style={{ padding: "4px 0", fontWeight: hi ? 700 : 400, color: hi ? "#1976d2" : "#222" }}>{v}</td>
    </tr>
  );
}

function Profile({
  dist, before, after,
}: { dist: number[]; before: (number | null)[]; after: (number | null)[] }) {
  const W = 780, H = 220, PAD = 34;
  const xs = dist;
  const allE = [...before, ...after].filter((v): v is number => v != null && isFinite(v));
  if (xs.length < 2 || allE.length === 0) return null;
  const xMax = xs[xs.length - 1] || 1;
  const eMin = Math.min(...allE), eMax = Math.max(...allE);
  const eSpan = Math.max(1, eMax - eMin);
  const px = (d: number) => PAD + (d / xMax) * (W - 2 * PAD);
  const py = (e: number) => H - PAD - ((e - eMin) / eSpan) * (H - 2 * PAD);
  // 欠測（null）で線を分割する（欠落区間を線でまたがない）
  const segs = (ele: (number | null)[]): string[] => {
    const out: string[] = [];
    let cur: string[] = [];
    ele.forEach((e, i) => {
      if (e == null || !isFinite(e)) {
        if (cur.length) {
          out.push(cur.join(" "));
          cur = [];
        }
      } else {
        cur.push(`${px(xs[i]).toFixed(1)},${py(e).toFixed(1)}`);
      }
    });
    if (cur.length) out.push(cur.join(" "));
    return out;
  };
  return (
    <svg width="100%" viewBox={`0 0 ${W} ${H}`} style={{ background: "#fbfbfd", border: "1px solid #eee", borderRadius: 8 }}>
      <text x={PAD} y={16} fontSize={11} fill="#999">{eMax.toFixed(0)} m</text>
      <text x={PAD} y={H - PAD + 14} fontSize={11} fill="#999">{eMin.toFixed(0)} m</text>
      <text x={W - PAD} y={H - PAD + 14} fontSize={11} fill="#999" textAnchor="end">{(xMax / 1000).toFixed(1)} km</text>
      {segs(before).map((p, i) => (
        <polyline key={`b${i}`} points={p} fill="none" stroke="#bbb" strokeWidth={1.5} />
      ))}
      {segs(after).map((p, i) => (
        <polyline key={`a${i}`} points={p} fill="none" stroke="#1976d2" strokeWidth={1.8} />
      ))}
    </svg>
  );
}
