//! The one page this build ships.
//!
//! It is deliberately small: pick a file, watch it go up, get a link back. The
//! chunking happens in the browser, the same way the FileSender client does it,
//! because that is the part that has to be tested against the server and not
//! hidden behind a form post.

use axum::response::Html;

pub const INDEX: &str = r#"<!doctype html>
<html lang="de">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Sendwerk</title>
<style>
  :root { color-scheme: light; }
  * { box-sizing: border-box; }
  body { margin: 0; font: 16px/1.55 -apple-system, "Segoe UI", Roboto, sans-serif; background: #f4f5f7; color: #1b1f24; }
  main { max-width: 640px; margin: 6vh auto; padding: 0 20px; }
  h1 { font-size: 30px; margin: 0 0 6px; letter-spacing: -.01em; }
  .lead { color: #5a636e; margin: 0 0 28px; }
  .card { background: #fff; border: 1px solid #e3e6ea; border-radius: 12px; padding: 24px; }
  label { display: block; font-weight: 600; margin-bottom: 8px; }
  input[type=file] { width: 100%; padding: 14px; border: 1px dashed #c7ccd3; border-radius: 8px; background: #fafbfc; }
  .row { display: flex; gap: 12px; margin-top: 18px; flex-wrap: wrap; }
  .row > div { flex: 1 1 160px; }
  input[type=number] { width: 100%; padding: 9px 10px; border: 1px solid #d6dae0; border-radius: 8px; font: inherit; }
  button { flex: 1 1 100%; padding: 13px 18px; border: 0; border-radius: 8px; background: #1f5eff; color: #fff; font: inherit; font-weight: 600; cursor: pointer; }
  button:disabled { background: #9bb2f5; cursor: default; }
  .bar { height: 8px; background: #e7ebf0; border-radius: 99px; overflow: hidden; margin-top: 20px; }
  .bar > span { display: block; height: 100%; width: 0; background: #1f5eff; transition: width .15s linear; }
  .state { margin-top: 12px; color: #5a636e; font-size: 14px; min-height: 20px; }
  .result { margin-top: 18px; padding: 16px; border-radius: 10px; background: #f0f5ff; border: 1px solid #cfdcff; word-break: break-all; }
  .result a { color: #1f5eff; font-weight: 600; }
  .err { color: #b3261e; }
  code { background: #eef1f5; padding: 1px 5px; border-radius: 4px; font-size: 14px; }
  footer { margin-top: 22px; color: #7a828c; font-size: 13px; }
</style>
</head>
<body>
<main>
  <h1>Sendwerk</h1>
  <p class="lead">Datei hochladen, Link weitergeben, fertig. Der Server schneidet die Datei in Stuecke, nimmt sie einzeln an und setzt sie beim Download wieder zusammen.</p>

  <div class="card">
    <label for="file">Datei</label>
    <input id="file" type="file">
    <div class="row">
      <div>
        <label for="days">Tage gueltig</label>
        <input id="days" type="number" min="1" max="20" value="7">
      </div>
      <div>
        <label for="limit">Downloads (0 = unbegrenzt)</label>
        <input id="limit" type="number" min="0" value="0">
      </div>
    </div>
    <div class="row">
      <button id="go" type="button">Hochladen</button>
    </div>
    <div class="bar"><span id="done"></span></div>
    <p class="state" id="state"></p>
    <div class="result" id="result" hidden></div>
  </div>

  <footer>Stuecke werden einzeln gesendet, ein zu frueher Abschluss wird abgelehnt und wiederholt.</footer>
</main>
<script>
const CHUNK = 5 * 1024 * 1024;
const $ = (id) => document.getElementById(id);
const setState = (text, error) => { const el = $("state"); el.textContent = text; el.className = "state" + (error ? " err" : ""); };

$("go").addEventListener("click", async () => {
  const file = $("file").files[0];
  if (!file) { setState("Bitte zuerst eine Datei auswaehlen.", true); return; }

  $("go").disabled = true;
  $("result").hidden = true;
  $("done").style.width = "0%";

  try {
    const transfer = await post("rest/transfer", {
      validity_days: Number($("days").value) || 7,
      max_downloads: Number($("limit").value) || 0,
    });
    const entry = await post(`rest/transfer/${transfer.id}/file`, { name: file.name, size: file.size });

    const chunks = entry.chunks;
    for (let index = 0; index < chunks; index++) {
      const start = index * entry.chunk_size;
      const blob = file.slice(start, Math.min(start + entry.chunk_size, file.size));
      await put(`rest/transfer/${transfer.id}/file/${entry.file_id}/chunk/${index}`, blob);
      $("done").style.width = Math.round(((index + 1) / chunks) * 100) + "%";
      setState(`Stueck ${index + 1} von ${chunks} angekommen`);
    }

    await post(`rest/transfer/${transfer.id}/complete`, {});
    const link = `download/${transfer.id}/${entry.file_id}`;
    $("result").hidden = false;
    $("result").innerHTML = `Fertig. <a href="${link}">${file.name} herunterladen</a><br>
      <small>Gueltig bis ${new Date(transfer.expires_at).toLocaleString("de-AT", { dateStyle: "medium", timeStyle: "short" })}, Transfer <code>${transfer.id}</code></small>`;
    setState("Transfer ist verfuegbar.");
  } catch (error) {
    setState(String(error.message || error), true);
  } finally {
    $("go").disabled = false;
  }
});

async function post(path, body) {
  const response = await fetch(path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!response.ok) throw new Error(await describe(response));
  return response.json();
}

async function put(path, blob) {
  const response = await fetch(path, { method: "PUT", body: blob });
  if (!response.ok) throw new Error(await describe(response));
}

async function describe(response) {
  try {
    const problem = await response.json();
    return problem.error ? `${problem.error}: ${problem.message}` : response.statusText;
  } catch {
    return `${response.status} ${response.statusText}`;
  }
}
</script>
</body>
</html>
"#;

pub const LOGIN: &str = r#"<!doctype html>
<html lang="de">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Sendwerk</title>
<style>body{font:16px/1.5 -apple-system,"Segoe UI",Roboto,sans-serif;background:#f4f5f7;color:#1b1f24}
main{max-width:420px;margin:12vh auto;padding:24px;background:#fff;border:1px solid #e3e6ea;border-radius:12px}
h1{font-size:24px;margin:0 0 14px}input,button{width:100%;padding:11px;font:inherit;border-radius:8px;border:1px solid #d6dae0}
button{margin-top:12px;border:0;background:#1f5eff;color:#fff;font-weight:600;cursor:pointer}p{color:#5a636e;font-size:14px}</style>
</head><body><main>
<h1>Sendwerk</h1>
<p>Diese Instanz ist zugangsbeschraenkt.</p>
<form method="get"><input name="code" type="password" placeholder="Zugangscode" autofocus><button>Weiter</button></form>
</main></body></html>
"#;

pub fn index() -> Html<&'static str> {
    Html(INDEX)
}

pub fn login() -> Html<&'static str> {
    Html(LOGIN)
}
