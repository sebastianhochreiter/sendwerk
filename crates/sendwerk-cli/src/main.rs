//! Command line client for Sendwerk.
//!
//! Commands:
//!   upload <file>...     create a transfer, upload chunks in parallel, complete
//!   download <id>        fetch files (resumes a partial .part file with Range)
//!   status <id>          show transfer state and missing chunks
//!   verify-receipt <f>   verify a signed handover receipt offline (Ed25519)
//!
//! Authentication: `--api-key` / `SENDWERK_API_KEY` (Bearer, scopes apply) or
//! `--access-code` / `SENDWERK_ACCESS_CODE` (instance gate). `--json` prints a
//! machine readable result on stdout.

use base64::Engine;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEFAULT_SERVER: &str = "https://files.sendwerk.eu";

#[derive(Debug, Default)]
struct Options {
    server: Option<String>,
    api_key: Option<String>,
    public_key: Option<String>,
    access_code: Option<String>,
    parallel: Option<usize>,
    recipients: Vec<String>,
    days: Option<u32>,
    description: Option<String>,
    resume: Option<String>,
    file_id: Option<String>,
    out: Option<PathBuf>,
    json: bool,
    help: bool,
    command: Option<String>,
    positional: Vec<String>,
}

fn usage() -> &'static str {
    "sendwerk-cli <command> [options]\n\
\n\
Commands:\n\
  upload <file>...        Upload files as one transfer\n\
  download <transfer-id>  Download all (or --file-id) files, resuming .part\n\
  status <transfer-id>    Show transfer state and missing chunks\n\
  verify-receipt <json>   Verify a signed handover receipt offline\n\
\n\
Options:\n\
  --server URL            Sendwerk base URL (default $SENDWERK_SERVER or https://files.sendwerk.eu)\n\
  --public-key HEX        Trusted receipt public key (from your operator)\n\
  --api-key KEY           API key (or $SENDWERK_API_KEY), sent as Bearer\n\
  --access-code CODE      Instance access code (or $SENDWERK_ACCESS_CODE)\n\
  --parallel N            Parallel chunk workers for upload (default 3)\n\
  --recipients a,b        Recipients for the upload (one mail each with own link)\n\
  --days N                Validity in days (1-20, default 7)\n\
  --description TEXT      Line shown above the files\n\
  --resume ID             Continue an interrupted upload into transfer ID\n\
  --file-id ID            Download only this file\n\
  --out DIR               Download directory (default current directory)\n\
  --json                  Machine readable result\n"
}

fn take_value(args: &[String], index: &mut usize, arg: &str, name: &str) -> Result<String, String> {
    if let Some((_, value)) = arg.split_once('=') {
        return Ok(value.to_string());
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{name} needs a value"))
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--help" || arg == "-h" {
            o.help = true;
        } else if arg == "--json" {
            o.json = true;
        } else if arg == "--server" || arg.starts_with("--server=") {
            o.server = Some(take_value(args, &mut i, arg, "--server")?);
        } else if arg == "--public-key" || arg.starts_with("--public-key=") {
            o.public_key = Some(take_value(args, &mut i, arg, "--public-key")?);
        } else if arg == "--api-key" || arg.starts_with("--api-key=") {
            o.api_key = Some(take_value(args, &mut i, arg, "--api-key")?);
        } else if arg == "--access-code" || arg.starts_with("--access-code=") {
            o.access_code = Some(take_value(args, &mut i, arg, "--access-code")?);
        } else if arg == "--parallel" || arg.starts_with("--parallel=") {
            o.parallel = Some(
                take_value(args, &mut i, arg, "--parallel")?
                    .parse()
                    .map_err(|_| "--parallel needs a number".to_string())?,
            );
        } else if arg == "--recipients" || arg.starts_with("--recipients=") {
            o.recipients = take_value(args, &mut i, arg, "--recipients")?
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        } else if arg == "--days" || arg.starts_with("--days=") {
            o.days = Some(
                take_value(args, &mut i, arg, "--days")?
                    .parse()
                    .map_err(|_| "--days needs a number".to_string())?,
            );
        } else if arg == "--description" || arg.starts_with("--description=") {
            o.description = Some(take_value(args, &mut i, arg, "--description")?);
        } else if arg == "--resume" || arg.starts_with("--resume=") {
            o.resume = Some(take_value(args, &mut i, arg, "--resume")?);
        } else if arg == "--file-id" || arg.starts_with("--file-id=") {
            o.file_id = Some(take_value(args, &mut i, arg, "--file-id")?);
        } else if arg == "--out" || arg.starts_with("--out=") {
            o.out = Some(PathBuf::from(take_value(args, &mut i, arg, "--out")?));
        } else if arg.starts_with('-') {
            return Err(format!("unknown option {arg}"));
        } else if o.command.is_none() {
            o.command = Some(arg.to_string());
        } else {
            o.positional.push(arg.to_string());
        }
        i += 1;
    }
    Ok(o)
}

struct Api {
    base: String,
    client: reqwest::blocking::Client,
    api_key: Option<String>,
    access_cookie: Option<String>,
}

impl Api {
    fn new(options: &Options) -> Result<Self, String> {
        let base = options
            .server
            .clone()
            .or_else(|| std::env::var("SENDWERK_SERVER").ok())
            .unwrap_or_else(|| DEFAULT_SERVER.to_string())
            .trim_end_matches('/')
            .to_string();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| e.to_string())?;
        let api_key = options
            .api_key
            .clone()
            .or_else(|| std::env::var("SENDWERK_API_KEY").ok())
            .filter(|value| !value.is_empty());
        let code = options
            .access_code
            .clone()
            .or_else(|| std::env::var("SENDWERK_ACCESS_CODE").ok())
            .filter(|value| !value.is_empty());
        let mut api = Self {
            base,
            client,
            api_key,
            access_cookie: None,
        };
        if api.api_key.is_none()
            && let Some(code) = code
        {
            let response = api
                .client
                .post(format!("{}/access", api.base))
                .form(&[("code", code.as_str())])
                .send()
                .map_err(|e| format!("access endpoint unreachable: {e}"))?;
            if let Some(cookie) = response
                .headers()
                .get_all("set-cookie")
                .iter()
                .filter_map(|value| value.to_str().ok())
                .find_map(|value| {
                    value
                        .split(';')
                        .next()
                        .filter(|pair| pair.starts_with("sendwerk_access="))
                })
            {
                api.access_cookie = Some(cookie.to_string());
            } else if !response.status().is_success() {
                return Err(format!("access code refused ({})", response.status()));
            }
        }
        Ok(api)
    }

    fn apply_auth(
        &self,
        mut request: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        if let Some(key) = &self.api_key {
            request = request.header("authorization", format!("Bearer {key}"));
        }
        if let Some(cookie) = &self.access_cookie {
            request = request.header("cookie", cookie);
        }
        request
    }

    fn error_text(response: reqwest::blocking::Response) -> String {
        let status = response.status();
        let body = response.text().unwrap_or_default();
        if let Ok(value) = serde_json::from_str::<Value>(&body) {
            let code = value.get("error").and_then(Value::as_str).unwrap_or("");
            let message = value.get("message").and_then(Value::as_str).unwrap_or("");
            format!("{status} {code}: {message}")
        } else {
            format!("{status}: {}", body.chars().take(200).collect::<String>())
        }
    }

    fn put_chunk(
        &self,
        transfer: &str,
        file_id: &str,
        index: u64,
        bytes: &[u8],
    ) -> Result<(), String> {
        let mut attempt = 0;
        loop {
            let request = self.apply_auth(
                self.client
                    .put(format!(
                        "{}/rest/transfer/{transfer}/file/{file_id}/chunk/{index}",
                        self.base
                    ))
                    .body(bytes.to_vec()),
            );
            match request.send() {
                Ok(response) if response.status().is_success() => return Ok(()),
                Ok(response) => {
                    let text = Self::error_text(response);
                    if attempt >= 2 || text.starts_with('4') {
                        return Err(format!("chunk {index}: {text}"));
                    }
                }
                Err(error) => {
                    if attempt >= 3 {
                        return Err(format!("chunk {index}: {error}"));
                    }
                }
            }
            attempt += 1;
            std::thread::sleep(Duration::from_millis(400 * (1 << attempt)));
        }
    }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

struct UploadFile {
    path: PathBuf,
    name: String,
    size: u64,
    file_id: String,
    chunk_size: u64,
    chunks: u64,
    sha256: String,
}

fn cmd_upload(api: &Api, options: &Options) -> Result<Value, String> {
    if options.positional.is_empty() {
        return Err("upload needs at least one file".into());
    }
    let mut uploads: Vec<UploadFile> = Vec::new();
    let mut files: Vec<(PathBuf, String, u64, String)> = Vec::new();
    for raw in &options.positional {
        let path = PathBuf::from(raw);
        let meta = std::fs::metadata(&path).map_err(|e| format!("{raw}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("{raw}: not a file"));
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("bad file name")?
            .to_string();
        let sha256 = sha256_file(&path)?;
        files.push((path, name, meta.len(), sha256));
    }

    let (transfer_id, existing): (String, Value) = if let Some(id) = &options.resume {
        let response = api
            .apply_auth(api.client.get(format!("{}/rest/transfer/{id}", api.base)))
            .send()
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(Api::error_text(response));
        }
        let view: Value = response.json().map_err(|e| e.to_string())?;
        if view["state"] != "uploading" {
            return Err(format!("transfer {id} is not uploading any more"));
        }
        (id.clone(), view)
    } else {
        let mut body = json!({
            "validity_days": options.days.unwrap_or(7),
            "recipients": options.recipients.clone(),
        });
        if let Some(description) = &options.description {
            body["description"] = json!(description);
        }
        let response = api
            .apply_auth(
                api.client
                    .post(format!("{}/rest/transfer", api.base))
                    .json(&body),
            )
            .send()
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(Api::error_text(response));
        }
        let view: Value = response.json().map_err(|e| e.to_string())?;
        (
            view["id"].as_str().ok_or("no transfer id")?.to_string(),
            view,
        )
    };

    for (path, name, size, sha256) in files {
        let existing_file = existing["files"]
            .as_array()
            .and_then(|list| {
                list.iter().find(|file| {
                    file["name"].as_str() == Some(name.as_str())
                        && file["size"].as_u64() == Some(size)
                })
            })
            .cloned();
        let file = if let Some(file) = existing_file {
            file
        } else {
            let response = api
                .apply_auth(
                    api.client
                        .post(format!("{}/rest/transfer/{transfer_id}/file", api.base))
                        .json(&json!({ "name": name, "size": size })),
                )
                .send()
                .map_err(|e| e.to_string())?;
            if !response.status().is_success() {
                return Err(Api::error_text(response));
            }
            let mut created: Value = response.json().map_err(|e| e.to_string())?;
            created["missing"] =
                json!((0..created["chunks"].as_u64().unwrap_or(0)).collect::<Vec<_>>());
            created
        };
        uploads.push(UploadFile {
            path,
            name,
            size,
            file_id: file["file_id"].as_str().ok_or("no file_id")?.to_string(),
            chunk_size: file["chunk_size"].as_u64().ok_or("no chunk_size")?,
            chunks: file["chunks"].as_u64().ok_or("no chunks")?,
            sha256,
        });
    }

    let workers = options.parallel.unwrap_or(3).clamp(1, 16);
    for upload in &uploads {
        // Progress per file is intentionally on stderr so --json stays clean.
        let missing: Vec<u64> =
            existing_or_empty(&transfer_id, api, &upload.file_id, upload.chunks)?;
        if missing.is_empty() {
            eprintln!("{}: all chunks present", upload.name);
            continue;
        }
        let index = Arc::new(AtomicUsize::new(0));
        let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let done = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..workers.min(missing.len()) {
                let missing = &missing;
                let index = Arc::clone(&index);
                let failure = Arc::clone(&failure);
                let done = Arc::clone(&done);
                let transfer_id = &transfer_id;
                scope.spawn(move || {
                    loop {
                        if failure.lock().map(|guard| guard.is_some()).unwrap_or(true) {
                            return;
                        }
                        let position = index.fetch_add(1, Ordering::SeqCst);
                        let Some(&chunk) = missing.get(position) else {
                            return;
                        };
                        let start = chunk * upload.chunk_size;
                        let end = (start + upload.chunk_size).min(upload.size);
                        let mut bytes = vec![0u8; (end - start) as usize];
                        let read_ok = (|| -> Result<(), String> {
                            let mut file = File::open(&upload.path).map_err(|e| e.to_string())?;
                            file.seek(SeekFrom::Start(start))
                                .map_err(|e| e.to_string())?;
                            file.read_exact(&mut bytes).map_err(|e| e.to_string())?;
                            Ok(())
                        })();
                        if let Err(error) = read_ok {
                            if let Ok(mut guard) = failure.lock() {
                                *guard = Some(error);
                            }
                            return;
                        }
                        if let Err(error) =
                            api.put_chunk(transfer_id, &upload.file_id, chunk, &bytes)
                        {
                            if let Ok(mut guard) = failure.lock() {
                                *guard = Some(error);
                            }
                            return;
                        }
                        let finished = done.fetch_add(1, Ordering::SeqCst) + 1;
                        eprintln!("{}: {}/{} chunks", upload.name, finished, missing.len());
                    }
                });
            }
        });
        if let Some(error) = failure.lock().ok().and_then(|guard| guard.clone()) {
            return Err(error);
        }
    }

    let mut hashes = serde_json::Map::new();
    for upload in &uploads {
        hashes.insert(upload.file_id.clone(), json!(upload.sha256));
    }
    let response = api
        .apply_auth(
            api.client
                .post(format!("{}/rest/transfer/{transfer_id}/complete", api.base))
                .json(&json!({ "sha256": hashes })),
        )
        .send()
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(Api::error_text(response));
    }
    let view: Value = response.json().map_err(|e| e.to_string())?;
    Ok(json!({
        "id": transfer_id,
        "url": format!("{}/t/{transfer_id}", api.base),
        "state": view["state"],
        "expires_at": view["expires_at"],
        "files": uploads.iter().map(|upload| json!({
            "file_id": upload.file_id,
            "name": upload.name,
            "size": upload.size,
            "chunks": upload.chunks,
            "chunk_size": upload.chunk_size,
            "sha256": upload.sha256,
        })).collect::<Vec<_>>(),
    }))
}

fn existing_or_empty(
    transfer_id: &str,
    api: &Api,
    file_id: &str,
    chunks: u64,
) -> Result<Vec<u64>, String> {
    let response = api
        .apply_auth(
            api.client
                .get(format!("{}/rest/transfer/{transfer_id}", api.base)),
        )
        .send()
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(Api::error_text(response));
    }
    let view: Value = response.json().map_err(|e| e.to_string())?;
    let missing = view["files"]
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|file| file["file_id"].as_str() == Some(file_id))
        })
        .and_then(|file| file["missing"].as_array())
        .map(|list| list.iter().filter_map(Value::as_u64).collect::<Vec<u64>>());
    Ok(missing.unwrap_or_else(|| (0..chunks).collect()))
}

fn cmd_status(api: &Api, options: &Options) -> Result<Value, String> {
    let id = options
        .positional
        .first()
        .ok_or("status needs a transfer id")?;
    let response = api
        .apply_auth(api.client.get(format!("{}/rest/transfer/{id}", api.base)))
        .send()
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(Api::error_text(response));
    }
    response.json().map_err(|e| e.to_string())
}

fn download_once(
    api: &Api,
    transfer: &str,
    file_id: &str,
    part: &mut File,
    offset: u64,
) -> Result<u64, String> {
    let mut request = api.apply_auth(
        api.client
            .get(format!("{}/download/{transfer}/{file_id}", api.base)),
    );
    if offset > 0 {
        request = request.header("range", format!("bytes={offset}-"));
    }
    let mut response = request.send().map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(Api::error_text(response));
    }
    let mut written = 0u64;
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|e| format!("connection dropped: {e}"))?;
        if read == 0 {
            break;
        }
        part.write_all(&buffer[..read]).map_err(|e| e.to_string())?;
        written += read as u64;
    }
    part.flush().map_err(|e| e.to_string())?;
    Ok(written)
}

fn cmd_download(api: &Api, options: &Options) -> Result<Value, String> {
    let id = options
        .positional
        .first()
        .ok_or("download needs a transfer id")?;
    let response = api
        .apply_auth(api.client.get(format!("{}/rest/transfer/{id}", api.base)))
        .send()
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(Api::error_text(response));
    }
    let view: Value = response.json().map_err(|e| e.to_string())?;
    let out_dir = options.out.clone().unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let mut downloaded = Vec::new();
    for file in view["files"].as_array().cloned().unwrap_or_default() {
        let file_id = file["file_id"]
            .as_str()
            .ok_or("file_id missing")?
            .to_string();
        if let Some(wanted) = &options.file_id
            && wanted != &file_id
        {
            continue;
        }
        let name = file["name"].as_str().unwrap_or(&file_id).to_string();
        let name = name.replace(['/', '\\'], "_");
        let size = file["size"].as_u64().unwrap_or(0);
        let expected = file["sha256"].as_str().map(str::to_string);
        let final_path = out_dir.join(&name);
        let part_path = out_dir.join(format!("{name}.part"));
        if final_path.exists()
            && std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0) == size
        {
            downloaded.push(json!({ "file_id": file_id, "name": name, "path": final_path, "resumed_from": size, "already_complete": true }));
            continue;
        }
        let mut part = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part_path)
            .map_err(|e| e.to_string())?;
        let mut offset = part.metadata().map(|m| m.len()).unwrap_or(0);
        let resumed_from = offset;
        let mut attempt = 0;
        while offset < size {
            match download_once(api, id, &file_id, &mut part, offset) {
                Ok(written) if written > 0 => {
                    offset += written;
                    attempt = 0;
                }
                Ok(_) => {
                    attempt += 1;
                    if attempt > 5 {
                        return Err(format!("{name}: server sent no more bytes at {offset}"));
                    }
                }
                Err(error) => {
                    attempt += 1;
                    if attempt > 5 {
                        return Err(format!("{name}: {error}"));
                    }
                    std::thread::sleep(Duration::from_millis(500 * (1 << attempt)));
                }
            }
        }
        if let Some(expected) = &expected {
            let actual = sha256_file(&part_path)?;
            if &actual != expected {
                return Err(format!(
                    "{name}: sha256 mismatch (got {actual}, expected {expected}); left as {}",
                    part_path.display()
                ));
            }
        }
        std::fs::rename(&part_path, &final_path).map_err(|e| e.to_string())?;
        downloaded.push(json!({
            "file_id": file_id,
            "name": name,
            "path": final_path,
            "bytes": offset,
            "resumed_from": resumed_from,
            "sha256": expected.unwrap_or_default(),
        }));
    }
    Ok(json!({ "id": id, "downloaded": downloaded }))
}

fn verify_receipt(path: &Path, expected_key: Option<&str>) -> Result<Value, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let envelope: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let canonical = envelope
        .get("receipt_json")
        .and_then(Value::as_str)
        .ok_or("envelope has no receipt_json")?;
    let public_hex = envelope
        .get("public_key")
        .and_then(Value::as_str)
        .ok_or("envelope has no public_key")?;
    let signature = envelope
        .get("signature")
        .and_then(Value::as_str)
        .ok_or("envelope has no signature")?;
    if public_hex.len() != 64 || !public_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("public_key is not a valid Ed25519 hex key".into());
    }
    if expected_key.is_some_and(|expected| !expected.eq_ignore_ascii_case(public_hex)) {
        return Err("receipt was signed by an untrusted key".into());
    }
    let public: Vec<u8> = (0..public_hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&public_hex[i..i + 2], 16))
        .collect::<Result<_, _>>()
        .map_err(|_| "public_key is not hex")?;
    let signature = base64::engine::general_purpose::STANDARD
        .decode(signature)
        .map_err(|e| e.to_string())?;
    let parsed: Value = serde_json::from_str(canonical).map_err(|e| e.to_string())?;
    if envelope.get("receipt") != Some(&parsed) {
        return Err("receipt and receipt_json differ".into());
    }
    UnparsedPublicKey::new(&ED25519, &public)
        .verify(canonical.as_bytes(), &signature)
        .map_err(|_| "signature does not match the receipt".to_string())?;
    Ok(parsed)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match parse_args(&args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("sendwerk-cli: {error}\n\n{}", usage());
            std::process::exit(2);
        }
    };
    if options.help || options.command.is_none() {
        print!("{}", usage());
        std::process::exit(if options.help { 0 } else { 2 });
    }
    let command = options.command.clone().unwrap_or_default();
    let result: Result<Value, String> = (|| match command.as_str() {
        "verify-receipt" => {
            let path = options
                .positional
                .first()
                .ok_or("verify-receipt needs a JSON file")?;
            let key = options
                .public_key
                .as_deref()
                .ok_or("verify-receipt requires --public-key from a trusted source")?;
            let receipt = verify_receipt(Path::new(path), Some(key))?;
            Ok(json!({ "valid": true, "receipt": receipt }))
        }
        "upload" => {
            let api = Api::new(&options)?;
            cmd_upload(&api, &options)
        }
        "download" => {
            let api = Api::new(&options)?;
            cmd_download(&api, &options)
        }
        "status" => {
            let api = Api::new(&options)?;
            cmd_status(&api, &options)
        }
        other => Err(format!("unknown command {other}")),
    })();
    match result {
        Ok(value) => {
            if options.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).unwrap_or_default()
                );
            } else if let Some(receipt) = value.get("receipt") {
                println!("Receipt valid.");
                println!(
                    "{}",
                    serde_json::to_string_pretty(receipt).unwrap_or_default()
                );
            } else if let Some(url) = value.get("url") {
                println!("{url}");
                if value.get("id").is_some() {
                    eprintln!("transfer {}", value["id"]);
                }
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).unwrap_or_default()
                );
            }
        }
        Err(error) => {
            eprintln!("sendwerk-cli: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_parsed_without_a_framework() {
        let args: Vec<String> = [
            "upload",
            "a.pdf",
            "b.pdf",
            "--server=https://files.example",
            "--parallel",
            "5",
            "--recipients",
            "a@x.at,b@x.at",
            "--json",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let options = parse_args(&args).expect("parse");
        assert_eq!(options.command.as_deref(), Some("upload"));
        assert_eq!(options.positional, vec!["a.pdf", "b.pdf"]);
        assert_eq!(options.server.as_deref(), Some("https://files.example"));
        assert_eq!(options.parallel, Some(5));
        assert_eq!(options.recipients, vec!["a@x.at", "b@x.at"]);
        assert!(options.json);
        assert!(parse_args(&["--nope".to_string()]).is_err());
    }

    #[test]
    fn a_receipt_verifies_offline_and_a_changed_one_does_not() {
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("key");
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("pair");
        let receipt =
            json!({"version": 1, "transfer_id": "t", "files": [{"name": "a.pdf", "sha256": "00"}]});
        let canonical = serde_json::to_string(&receipt).expect("json");
        let signature = pair.sign(canonical.as_bytes());
        let public_hex: String = pair
            .public_key()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let envelope = json!({
            "algorithm": "ed25519",
            "public_key": public_hex,
            "receipt": receipt,
            "receipt_json": canonical,
            "signature": base64::engine::general_purpose::STANDARD.encode(signature.as_ref()),
        });
        let path = std::env::temp_dir().join(format!("sendwerk-receipt-{}.json", uuid_like()));
        std::fs::write(&path, envelope.to_string()).expect("write");
        assert!(verify_receipt(&path, None).is_ok());

        let tampered = envelope.to_string().replace("a.pdf", "b.pdf");
        std::fs::write(&path, tampered).expect("write");
        assert!(verify_receipt(&path, None).is_err());
        std::fs::remove_file(&path).ok();
    }

    fn uuid_like() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{nanos}-{}", std::process::id())
    }
}
