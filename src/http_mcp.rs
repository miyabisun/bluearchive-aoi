//! Local Streamable HTTP MCP server (`127.0.0.1` only, `POST /mcp`, JSON-RPC 2.0).
//!
//! Embedded in the running Aoi GUI process so agents can inspect the captured Blue Archive
//! window state, recognition output, and on-demand screenshots. Designed with a modular
//! `ToolProvider` / `McpRouter` boundary so follow-up tasks (such as GPUI UI inspection and
//! control) can register additional tool groups without changing the HTTP transport or
//! security layer.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde_json::{Map, Value, json};

use crate::{
    app,
    live::{
        ImageOutputFormat, LiveState, ScreenshotTarget, base64_encode, default_screenshot_dir,
        encode_image, now_epoch_ms, place_json, save_temp_screenshot, screen_json, status_label,
    },
};

/// Default loopback TCP port for Aoi's embedded Streamable HTTP MCP server.
pub const DEFAULT_PORT: u16 = 4731;
/// Environment variable that overrides the HTTP MCP port (`0` for ephemeral, `off` to disable).
pub const PORT_ENV: &str = "AOI_MCP_PORT";
/// Maximum accepted HTTP request body size (256 KiB).
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// Maximum accepted HTTP request header section size (16 KiB).
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Maximum number of HTTP headers accepted on a single request.
pub const MAX_HEADERS: usize = 64;
/// Maximum concurrent in-flight HTTP MCP requests.
const MAX_CONCURRENT_REQUESTS: usize = 16;
/// Socket read/write timeout for a single HTTP request.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Supported MCP protocol versions; the newest is used when the client asks for another.
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// JSON-RPC 2.0 error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Minimum and maximum allowed `max_width` resize parameter for `capture_screenshot`.
const MIN_RESIZE_WIDTH: u32 = 64;
const MAX_RESIZE_WIDTH: u32 = 7680;

/// Port configuration resolved from `AOI_MCP_PORT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortConfig {
    Disabled,
    Port(u16),
}

impl PortConfig {
    /// Parses a port configuration value:
    /// - `None` or empty -> `Port(DEFAULT_PORT)`
    /// - `"off"`, `"false"`, `"none"`, `"disabled"` (case-insensitive) -> `Disabled`
    /// - `"0"`..=`"65535"` -> `Port(port)` (`0` asks the OS for an ephemeral port)
    /// - Anything else -> `Err(reason)`
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Port(DEFAULT_PORT));
        };
        if trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("disabled")
        {
            return Ok(Self::Disabled);
        }
        trimmed
            .parse::<u16>()
            .map(Self::Port)
            .map_err(|_| format!("invalid {PORT_ENV} value: {trimmed:?}"))
    }

    /// Reads `AOI_MCP_PORT` from the process environment. On invalid values, logs to stderr
    /// and disables the HTTP server safely so the GUI still launches.
    pub fn from_env() -> Self {
        let raw = std::env::var(PORT_ENV).ok();
        match Self::parse(raw.as_deref()) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("[aoi-mcp] {err}; disabling local HTTP MCP server");
                Self::Disabled
            }
        }
    }
}

/// Result returned by an MCP tool invocation.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub content: Vec<Value>,
    pub is_error: bool,
}

impl ToolOutput {
    /// Returns a successful tool result carrying JSON serialized as MCP text content.
    pub fn json(value: &Value) -> Self {
        Self {
            content: vec![json!({ "type": "text", "text": value.to_string() })],
            is_error: false,
        }
    }

    /// Returns an error tool result carrying JSON serialized as MCP text content.
    pub fn error_json(value: &Value) -> Self {
        Self {
            content: vec![json!({ "type": "text", "text": value.to_string() })],
            is_error: true,
        }
    }

    /// Returns a successful tool result with an MCP image content block plus metadata text.
    pub fn image_with_meta(mime_type: &str, data_base64: &str, meta: &Value) -> Self {
        Self {
            content: vec![
                json!({
                    "type": "image",
                    "data": data_base64,
                    "mimeType": mime_type,
                }),
                json!({
                    "type": "text",
                    "text": meta.to_string(),
                }),
            ],
            is_error: false,
        }
    }
}

/// Extensible group of MCP tools mounted on `McpRouter`.
pub trait ToolProvider: Send + Sync {
    fn list_tools(&self) -> Vec<Value>;
    fn call_tool(&self, name: &str, arguments: &Map<String, Value>) -> Option<ToolOutput>;
}

/// JSON-RPC / MCP request router aggregating one or more `ToolProvider` instances.
#[derive(Default)]
pub struct McpRouter {
    providers: Vec<Arc<dyn ToolProvider>>,
}

impl McpRouter {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_provider(mut self, provider: Arc<dyn ToolProvider>) -> Self {
        self.providers.push(provider);
        self
    }

    /// Handles a validated HTTP request targeting this MCP server.
    pub fn handle_http(&self, req: &HttpRequest) -> HttpResponse {
        if let Some(rejection) = validate_http_headers(&req.method, &req.path, &req.headers) {
            return rejection;
        }
        self.handle_json_rpc(&req.body)
    }

    /// Dispatches a single JSON-RPC 2.0 payload for `POST /mcp`.
    pub fn handle_json_rpc(&self, body: &[u8]) -> HttpResponse {
        let Ok(message) = serde_json::from_slice::<Value>(body) else {
            return json_rpc_response(
                400,
                "Bad Request",
                &Value::Null,
                Err((PARSE_ERROR, "Parse error".to_owned())),
            );
        };
        let Some(obj) = message.as_object() else {
            return json_rpc_response(
                400,
                "Bad Request",
                &Value::Null,
                Err((INVALID_REQUEST, "Invalid Request".to_owned())),
            );
        };
        let id = obj.get("id");
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            let is_response = obj.contains_key("result") || obj.contains_key("error");
            if is_response {
                return HttpResponse::empty(202, "Accepted");
            }
            return json_rpc_response(
                400,
                "Bad Request",
                id.unwrap_or(&Value::Null),
                Err((INVALID_REQUEST, "Invalid Request".to_owned())),
            );
        };
        let Some(id) = id else {
            // Notification (e.g. `notifications/initialized`): accepted with no JSON body.
            return HttpResponse::empty(202, "Accepted");
        };
        let params = obj.get("params").unwrap_or(&Value::Null);
        let outcome = match method {
            "initialize" => Ok(Self::initialize(params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.list_tools() })),
            "tools/call" => self.call_tool(params),
            _ => Err((METHOD_NOT_FOUND, format!("Method not found: {method}"))),
        };
        json_rpc_response(200, "OK", id, outcome)
    }

    fn initialize(params: &Value) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = asked
            .filter(|v| VERSIONS.contains(v))
            .unwrap_or(VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "bluearchive-aoi",
                "version": app::VERSION,
            },
            "instructions": "実行中の Aoi からブルーアーカイブのウィンドウ捕捉状態・認識画面・オンデマンドスクリーンショットを取得し、Aoi 本体の画面状態把握・集計データ参照・UI 操作（タブ切替・アコーディオン開閉・一時停止・育成計画操作・予約切替・設定変更・エクスポート）をライブで行えます。",
        })
    }

    fn list_tools(&self) -> Vec<Value> {
        let mut all = Vec::new();
        for provider in &self.providers {
            all.extend(provider.list_tools());
        }
        all
    }

    fn call_tool(&self, params: &Value) -> Result<Value, (i64, String)> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err((
                INVALID_PARAMS,
                "tools/call needs the tool's name".to_owned(),
            ));
        };
        let empty = Map::new();
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(map)) => map,
            Some(_) => {
                return Err((
                    INVALID_PARAMS,
                    "tools/call arguments must be an object".to_owned(),
                ));
            }
        };
        for provider in &self.providers {
            if let Some(output) = provider.call_tool(name, arguments) {
                return Ok(json!({
                    "content": output.content,
                    "isError": output.is_error,
                }));
            }
        }
        Err((INVALID_PARAMS, format!("Unknown tool: {name}")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    Inline,
    File,
}

impl OutputMode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "inline" => Some(Self::Inline),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

struct CaptureArgs {
    target: ScreenshotTarget,
    output: OutputMode,
    format: ImageOutputFormat,
    max_width: Option<u32>,
}

fn parse_capture_args(args: &Map<String, Value>) -> Result<CaptureArgs, ToolOutput> {
    let target = match args.get("target") {
        None | Some(Value::Null) => ScreenshotTarget::Game,
        Some(Value::String(s)) => ScreenshotTarget::parse(s).ok_or_else(|| {
            ToolOutput::error_json(&json!({
                "error": "invalid_target",
                "message": "target は \"game\" / \"overlay\" / \"window\" のいずれかを指定してください",
            }))
        })?,
        Some(_) => {
            return Err(ToolOutput::error_json(&json!({
                "error": "invalid_target",
                "message": "target は文字列（\"game\" / \"overlay\" / \"window\"）で指定してください",
            })));
        }
    };

    let output = match args.get("output") {
        None | Some(Value::Null) => OutputMode::Inline,
        Some(Value::String(s)) => OutputMode::parse(s).ok_or_else(|| {
            ToolOutput::error_json(&json!({
                "error": "invalid_output",
                "message": "output は \"inline\" / \"file\" のいずれかを指定してください",
            }))
        })?,
        Some(_) => {
            return Err(ToolOutput::error_json(&json!({
                "error": "invalid_output",
                "message": "output は文字列（\"inline\" / \"file\"）で指定してください",
            })));
        }
    };

    let format = match args.get("format") {
        None | Some(Value::Null) => ImageOutputFormat::Png,
        Some(Value::String(s)) => ImageOutputFormat::parse(s).ok_or_else(|| {
            ToolOutput::error_json(&json!({
                "error": "invalid_format",
                "message": "format は \"png\" / \"jpeg\" のいずれかを指定してください",
            }))
        })?,
        Some(_) => {
            return Err(ToolOutput::error_json(&json!({
                "error": "invalid_format",
                "message": "format は文字列（\"png\" / \"jpeg\"）で指定してください",
            })));
        }
    };

    let max_width = match args.get("max_width") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let parsed = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&w| (MIN_RESIZE_WIDTH..=MAX_RESIZE_WIDTH).contains(&w));
            let Some(width) = parsed else {
                return Err(ToolOutput::error_json(&json!({
                    "error": "invalid_max_width",
                    "message": format!(
                        "max_width は {MIN_RESIZE_WIDTH}〜{MAX_RESIZE_WIDTH} の整数で指定してください"
                    ),
                })));
            };
            Some(width)
        }
    };

    Ok(CaptureArgs {
        target,
        output,
        format,
        max_width,
    })
}

/// Built-in MCP tools backed by `LiveState`: `get_game_state` and `capture_screenshot`.
pub struct LiveTools {
    live: LiveState,
    screenshot_dir: PathBuf,
}

impl LiveTools {
    pub fn new(live: LiveState) -> Self {
        Self {
            live,
            screenshot_dir: default_screenshot_dir(),
        }
    }

    /// Overrides the temp directory used for `output: "file"` (intended for tests).
    #[must_use]
    pub fn with_screenshot_dir(mut self, dir: PathBuf) -> Self {
        self.screenshot_dir = dir;
        self
    }

    fn get_game_state(&self) -> ToolOutput {
        ToolOutput::json(&self.live.state_json())
    }

    fn acquire_target_image(
        &self,
        target: ScreenshotTarget,
        obs: &crate::live::LiveObservation,
        status_str: &str,
        status_detail: Option<&str>,
    ) -> Result<(image::RgbImage, bool, Option<Value>), ToolOutput> {
        match target {
            ScreenshotTarget::Game => match self.live.capture_game_frame() {
                Ok(Some(frame)) => Ok((frame, false, None)),
                Ok(None) => Err(ToolOutput::error_json(&json!({
                    "error": "no_game_frame",
                    "status": status_str,
                    "status_detail": status_detail,
                    "message": "ブルーアーカイブのフレームがありません（ゲーム未起動、または捕捉待機中です）",
                }))),
                Err(detail) => Err(ToolOutput::error_json(&json!({
                    "error": "capture_failed",
                    "status": status_str,
                    "message": detail,
                }))),
            },
            ScreenshotTarget::Overlay => match self.live.capture_game_frame() {
                Ok(Some(frame)) => {
                    let composed = self.live.composite_overlay(frame, obs);
                    Ok((
                        composed.image,
                        composed.overlay_active,
                        composed.overlay_meta,
                    ))
                }
                Ok(None) => Err(ToolOutput::error_json(&json!({
                    "error": "no_game_frame",
                    "status": status_str,
                    "status_detail": status_detail,
                    "message": "オーバーレイ合成元のゲームフレームがありません（ゲーム未起動、または捕捉待機中です）",
                }))),
                Err(detail) => Err(ToolOutput::error_json(&json!({
                    "error": "capture_failed",
                    "status": status_str,
                    "message": detail,
                }))),
            },
            ScreenshotTarget::Window => match self.live.capture_aoi_window() {
                Ok(frame) => Ok((frame, false, None)),
                Err(err) => Err(ToolOutput::error_json(&json!({
                    "error": err.code(),
                    "status": status_str,
                    "message": err.message(),
                }))),
            },
        }
    }

    fn capture_screenshot(&self, args: &Map<String, Value>) -> ToolOutput {
        let parsed = match parse_capture_args(args) {
            Ok(args) => args,
            Err(err) => return err,
        };
        let obs = self.live.snapshot();
        let (status_str, status_detail) = status_label(&obs.status);

        let (image, overlay_active, overlay_meta) =
            match self.acquire_target_image(parsed.target, &obs, status_str, status_detail) {
                Ok(acquired) => acquired,
                Err(err) => return err,
            };

        let encoded = match encode_image(image, parsed.format, parsed.max_width) {
            Ok(encoded) => encoded,
            Err(message) => {
                return ToolOutput::error_json(&json!({
                    "error": "encode_failed",
                    "message": message,
                }));
            }
        };

        let captured_epoch_ms = now_epoch_ms();
        let byte_len = encoded.bytes.len();
        let mut meta = json!({
            "target": parsed.target.as_str(),
            "output": match parsed.output {
                OutputMode::Inline => "inline",
                OutputMode::File => "file",
            },
            "format": encoded.format.as_str(),
            "mime_type": encoded.format.mime_type(),
            "width": encoded.width,
            "height": encoded.height,
            "original_width": encoded.original_width,
            "original_height": encoded.original_height,
            "bytes": byte_len,
            "status": status_str,
            "screen": screen_json(&obs.status, obs.screen),
            "place": place_json(obs.place),
            "overlay_active": overlay_active,
            "captured_epoch_ms": captured_epoch_ms,
        });
        if let Some(extra) = overlay_meta
            && let Some(obj) = meta.as_object_mut()
        {
            obj.insert("overlay".to_owned(), extra);
        }

        match parsed.output {
            OutputMode::Inline => {
                let data_base64 = base64_encode(&encoded.bytes);
                drop(encoded.bytes);
                ToolOutput::image_with_meta(encoded.format.mime_type(), &data_base64, &meta)
            }
            OutputMode::File => {
                let saved = save_temp_screenshot(
                    &self.screenshot_dir,
                    parsed.target,
                    encoded.format,
                    &encoded.bytes,
                );
                drop(encoded.bytes);
                match saved {
                    Ok(path) => {
                        if let Some(obj) = meta.as_object_mut() {
                            obj.insert("path".to_owned(), json!(path.to_string_lossy()));
                        }
                        ToolOutput::json(&meta)
                    }
                    Err(message) => ToolOutput::error_json(&json!({
                        "error": "save_failed",
                        "message": message,
                    })),
                }
            }
        }
    }
}

impl ToolProvider for LiveTools {
    fn list_tools(&self) -> Vec<Value> {
        vec![
            json!({
                "name": "get_game_state",
                "description": "実行中の Aoi が観測しているブルーアーカイブの取り込み元・ウィンドウ状態（座標・サイズ・前面状態・捕捉方式）、Status、Place、認識中の画面種別、蓄積件数および認識診断情報を構造化 JSON で返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                },
            }),
            json!({
                "name": "capture_screenshot",
                "description": "実行中のブルーアーカイブ生画面（\"game\"）、オーバーレイ合成画面（\"overlay\"）、または Aoi 本体ウィンドウ（\"window\"）のスクリーンショットをオンデマンドで取得する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "target": {
                            "type": "string",
                            "enum": ["game", "overlay", "window"],
                            "description": "撮影対象。\"game\": ゲーム生画面（既定）、\"overlay\": 生画面へ現在のオーバーレイを合成（未有効時は生画面 + overlay_active: false）、\"window\": Aoi 本体ウィンドウ",
                        },
                        "output": {
                            "type": "string",
                            "enum": ["inline", "file"],
                            "description": "返却形式。\"inline\": MCP image (base64) とメタ情報（既定）、\"file\": システム一時フォルダへ保存し絶対パスを返す",
                        },
                        "format": {
                            "type": "string",
                            "enum": ["png", "jpeg"],
                            "description": "画像フォーマット（既定 \"png\"）",
                        },
                        "max_width": {
                            "type": "integer",
                            "minimum": MIN_RESIZE_WIDTH,
                            "maximum": MAX_RESIZE_WIDTH,
                            "description": "指定時はこの幅以下へアスペクト比を維持して縮小する",
                        },
                    },
                },
            }),
        ]
    }

    fn call_tool(&self, name: &str, arguments: &Map<String, Value>) -> Option<ToolOutput> {
        match name {
            "get_game_state" => Some(self.get_game_state()),
            "capture_screenshot" => Some(self.capture_screenshot(arguments)),
            _ => None,
        }
    }
}

/// Parsed HTTP/1.1 request.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// Serialized HTTP/1.1 response.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub extra_headers: Vec<(&'static str, String)>,
    pub content_type: Option<&'static str>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    fn empty(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            extra_headers: Vec::new(),
            content_type: None,
            body: Vec::new(),
        }
    }

    fn json_value(status: u16, reason: &'static str, value: &Value) -> Self {
        Self {
            status,
            reason,
            extra_headers: Vec::new(),
            content_type: Some("application/json; charset=utf-8"),
            body: value.to_string().into_bytes(),
        }
    }

    fn with_header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.extra_headers.push((name, value.into()));
        self
    }

    fn write_to(&self, stream: &mut impl Write) -> std::io::Result<()> {
        write!(stream, "HTTP/1.1 {} {}\r\n", self.status, self.reason)?;
        if let Some(ct) = self.content_type {
            write!(stream, "Content-Type: {ct}\r\n")?;
        }
        for (name, value) in &self.extra_headers {
            write!(stream, "{name}: {value}\r\n")?;
        }
        write!(
            stream,
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            self.body.len()
        )?;
        if !self.body.is_empty() {
            stream.write_all(&self.body)?;
        }
        stream.flush()
    }
}

fn json_rpc_response(
    status: u16,
    reason: &'static str,
    id: &Value,
    outcome: Result<Value, (i64, String)>,
) -> HttpResponse {
    let body = match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }),
    };
    HttpResponse::json_value(status, reason, &body)
}

/// Allows only `http://127.0.0.1[:port]` and `http://localhost[:port]` browser origins.
pub fn origin_allowed(origin: &str) -> bool {
    let Some(host_port) = origin.strip_prefix("http://") else {
        return false;
    };
    host_port_is_loopback(host_port)
}

/// Allows only `127.0.0.1[:port]` and `localhost[:port]` `Host` headers (DNS rebinding guard).
pub fn host_allowed(host: &str) -> bool {
    host_port_is_loopback(host.trim())
}

fn host_port_is_loopback(host_port: &str) -> bool {
    let (host, port) = match host_port.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (host_port, None),
    };
    if !(host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1") {
        return false;
    }
    match port {
        None => true,
        Some(p) => {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok()
        }
    }
}

fn is_json_content_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

fn validate_http_headers(
    method: &str,
    path: &str,
    headers: &HashMap<String, String>,
) -> Option<HttpResponse> {
    if path != "/mcp" {
        return Some(HttpResponse::json_value(
            404,
            "Not Found",
            &json!({ "error": "not_found", "message": "only POST /mcp is served" }),
        ));
    }
    if method != "POST" {
        return Some(
            HttpResponse::json_value(
                405,
                "Method Not Allowed",
                &json!({ "error": "method_not_allowed", "message": "use POST /mcp" }),
            )
            .with_header("Allow", "POST"),
        );
    }
    if let Some(origin) = headers.get("origin")
        && !origin_allowed(origin)
    {
        return Some(HttpResponse::json_value(
            403,
            "Forbidden",
            &json!({
                "error": "foreign_origin",
                "message": "cross-origin browser requests are forbidden",
            }),
        ));
    }
    if let Some(host) = headers.get("host")
        && !host_allowed(host)
    {
        return Some(HttpResponse::json_value(
            403,
            "Forbidden",
            &json!({
                "error": "foreign_host",
                "message": "non-loopback Host header is forbidden",
            }),
        ));
    }
    let has_json = headers
        .get("content-type")
        .is_some_and(|ct| is_json_content_type(ct));
    if !has_json {
        return Some(HttpResponse::json_value(
            415,
            "Unsupported Media Type",
            &json!({
                "error": "unsupported_media_type",
                "message": "Content-Type must be application/json",
            }),
        ));
    }
    None
}

/// Handle to a running background local HTTP MCP server thread; stops cleanly on drop.
pub struct ServerHandle {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ServerHandle {
    /// Local loopback address the server is listening on (useful when port `0` is bound).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Signals the accept loop to stop and waits for the listener thread to exit.
    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Connect once to wake a blocking `TcpListener::accept` immediately.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Binds `127.0.0.1:<port>` and starts serving Streamable HTTP MCP requests on a background
/// thread. Returns `Ok(None)` when `PortConfig::Disabled`.
pub fn start(port: PortConfig, router: Arc<McpRouter>) -> Result<Option<ServerHandle>, String> {
    let PortConfig::Port(port) = port else {
        return Ok(None);
    };
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|err| format!("127.0.0.1:{port} のバインドに失敗しました: {err}"))?;
    let addr = listener
        .local_addr()
        .map_err(|err| format!("ローカルアドレスの取得に失敗しました: {err}"))?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_loop = Arc::clone(&shutdown);
    let active = Arc::new(AtomicUsize::new(0));

    let thread = thread::Builder::new()
        .name("aoi-http-mcp".to_owned())
        .spawn(move || {
            for incoming in listener.incoming() {
                if shutdown_loop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = incoming else {
                    continue;
                };
                if shutdown_loop.load(Ordering::SeqCst) {
                    break;
                }
                let current = active.fetch_add(1, Ordering::AcqRel);
                if current >= MAX_CONCURRENT_REQUESTS {
                    active.fetch_sub(1, Ordering::AcqRel);
                    let mut stream = stream;
                    let _ = HttpResponse::json_value(
                        503,
                        "Service Unavailable",
                        &json!({ "error": "busy", "message": "too many concurrent requests" }),
                    )
                    .write_to(&mut stream);
                    continue;
                }
                let router = Arc::clone(&router);
                let active_guard = Arc::clone(&active);
                let spawned = thread::Builder::new()
                    .name("aoi-http-mcp-req".to_owned())
                    .spawn(move || {
                        struct ActiveGuard(Arc<AtomicUsize>);
                        impl Drop for ActiveGuard {
                            fn drop(&mut self) {
                                self.0.fetch_sub(1, Ordering::AcqRel);
                            }
                        }
                        let _guard = ActiveGuard(active_guard);
                        serve_connection(stream, &router);
                    });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::AcqRel);
                }
            }
        })
        .map_err(|err| format!("HTTP MCP スレッドの起動に失敗しました: {err}"))?;

    Ok(Some(ServerHandle {
        addr,
        shutdown,
        thread: Some(thread),
    }))
}

/// Starts Aoi's default live HTTP MCP server using `AOI_MCP_PORT`.
/// Bind failures are logged to stderr and return `None` so the GUI never crashes.
pub fn start_live_default(live: LiveState) -> Option<ServerHandle> {
    let config = PortConfig::from_env();
    let router = Arc::new(McpRouter::new().with_provider(Arc::new(LiveTools::new(live))));
    match start(config, router) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("[aoi-mcp] {err}");
            None
        }
    }
}

/// Starts Aoi's full local HTTP MCP server (`LiveTools` + `UiTools`) using `AOI_MCP_PORT`.
/// Bind failures are logged to stderr and return `None` so the GUI never crashes.
pub fn start_app_default(live: LiveState, ui_bridge: crate::ui::UiBridge) -> Option<ServerHandle> {
    let config = PortConfig::from_env();
    let router = Arc::new(
        McpRouter::new()
            .with_provider(Arc::new(LiveTools::new(live)))
            .with_provider(Arc::new(crate::ui::UiTools::new(ui_bridge))),
    );
    match start(config, router) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("[aoi-mcp] {err}");
            None
        }
    }
}

fn serve_connection(stream: TcpStream, router: &McpRouter) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let response = match read_http_request(&mut reader) {
        Ok(req) => router.handle_http(&req),
        Err(err_response) => err_response,
    };
    let _ = response.write_to(&mut writer);
}

fn read_line_limited(reader: &mut impl BufRead, max_bytes: usize) -> Result<String, HttpResponse> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                &json!({ "error": "read_failed", "message": "failed to read HTTP request" }),
            )
        })?;
        if available.is_empty() {
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                return Err(HttpResponse::json_value(
                    431,
                    "Request Header Fields Too Large",
                    &json!({
                        "error": "headers_too_large",
                        "message": "HTTP header size limit exceeded",
                    }),
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let take = available.len();
        if buf.len() + take > max_bytes {
            return Err(HttpResponse::json_value(
                431,
                "Request Header Fields Too Large",
                &json!({
                    "error": "headers_too_large",
                    "message": "HTTP header size limit exceeded",
                }),
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(take);
    }
    String::from_utf8(buf).map_err(|_| {
        HttpResponse::json_value(
            400,
            "Bad Request",
            &json!({ "error": "invalid_utf8", "message": "HTTP headers must be valid UTF-8" }),
        )
    })
}

fn read_headers(
    reader: &mut impl BufRead,
    initial_bytes: usize,
) -> Result<HashMap<String, String>, HttpResponse> {
    let mut header_bytes = initial_bytes;
    let mut headers = HashMap::new();
    let mut count = 0usize;
    loop {
        let remaining = MAX_HEADER_BYTES.saturating_sub(header_bytes);
        let line = read_line_limited(reader, remaining.max(2))?;
        header_bytes += line.len();
        if header_bytes > MAX_HEADER_BYTES {
            return Err(HttpResponse::json_value(
                431,
                "Request Header Fields Too Large",
                &json!({
                    "error": "headers_too_large",
                    "message": "HTTP header size limit exceeded",
                }),
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return Ok(headers);
        }
        count += 1;
        if count > MAX_HEADERS {
            return Err(HttpResponse::json_value(
                431,
                "Request Header Fields Too Large",
                &json!({ "error": "too_many_headers", "message": "too many HTTP headers" }),
            ));
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            return Err(HttpResponse::json_value(
                400,
                "Bad Request",
                &json!({ "error": "bad_header", "message": "malformed HTTP header" }),
            ));
        };
        let key = name.trim().to_ascii_lowercase();
        let is_single_valued = matches!(
            key.as_str(),
            "host" | "origin" | "content-length" | "content-type"
        );
        if is_single_valued && headers.contains_key(&key) {
            return Err(HttpResponse::json_value(
                400,
                "Bad Request",
                &json!({
                    "error": "duplicate_header",
                    "message": format!("duplicate {key} header is forbidden"),
                }),
            ));
        }
        headers.insert(key, value.trim().to_owned());
    }
}

fn read_http_request(reader: &mut impl BufRead) -> Result<HttpRequest, HttpResponse> {
    let request_line = read_line_limited(reader, MAX_HEADER_BYTES)?;
    let trimmed_line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed_line.split_whitespace();
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HttpResponse::json_value(
            400,
            "Bad Request",
            &json!({ "error": "bad_request_line", "message": "malformed HTTP request line" }),
        ));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(HttpResponse::json_value(
            505,
            "HTTP Version Not Supported",
            &json!({ "error": "unsupported_http_version", "message": "HTTP/1.x required" }),
        ));
    }

    let headers = read_headers(reader, request_line.len())?;

    // Reject path, method, Origin, Host, and Content-Type mismatches before reading the body.
    if let Some(rejection) = validate_http_headers(method, target, &headers) {
        return Err(rejection);
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|te| te.to_ascii_lowercase().contains("chunked"));
    let body = if is_chunked {
        read_chunked_body(reader)?
    } else if let Some(cl) = headers.get("content-length") {
        let len = cl.parse::<usize>().map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                &json!({ "error": "bad_content_length", "message": "invalid Content-Length" }),
            )
        })?;
        if len > MAX_BODY_BYTES {
            return Err(HttpResponse::json_value(
                413,
                "Payload Too Large",
                &json!({
                    "error": "payload_too_large",
                    "message": format!("request body exceeds {MAX_BODY_BYTES} bytes"),
                }),
            ));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                &json!({ "error": "incomplete_body", "message": "unexpected EOF reading body" }),
            )
        })?;
        buf
    } else {
        return Err(HttpResponse::json_value(
            411,
            "Length Required",
            &json!({
                "error": "length_required",
                "message": "Content-Length header is required",
            }),
        ));
    };

    Ok(HttpRequest {
        method: method.to_owned(),
        path: target.to_owned(),
        headers,
        body,
    })
}

fn read_chunked_body(reader: &mut impl BufRead) -> Result<Vec<u8>, HttpResponse> {
    let mut body = Vec::new();
    loop {
        let size_line = read_line_limited(reader, 128)?;
        let size_hex = size_line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(size_hex, 16).map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                &json!({ "error": "bad_chunk", "message": "invalid chunk size" }),
            )
        })?;
        if chunk_len == 0 {
            // Drain trailing CRLF / trailer lines up to empty line.
            loop {
                let trailer = read_line_limited(reader, 1024)?;
                if trailer.trim_end_matches(['\r', '\n']).is_empty() {
                    break;
                }
            }
            return Ok(body);
        }
        if body.len().saturating_add(chunk_len) > MAX_BODY_BYTES {
            return Err(HttpResponse::json_value(
                413,
                "Payload Too Large",
                &json!({
                    "error": "payload_too_large",
                    "message": format!("request body exceeds {MAX_BODY_BYTES} bytes"),
                }),
            ));
        }
        let start = body.len();
        body.resize(start + chunk_len, 0);
        reader.read_exact(&mut body[start..]).map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                &json!({ "error": "incomplete_chunk", "message": "unexpected EOF reading chunk" }),
            )
        })?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).map_err(|_| {
            HttpResponse::json_value(
                400,
                "Bad Request",
                &json!({ "error": "bad_chunk", "message": "missing CRLF after chunk" }),
            )
        })?;
        if crlf != *b"\r\n" {
            return Err(HttpResponse::json_value(
                400,
                "Bad Request",
                &json!({ "error": "bad_chunk", "message": "expected CRLF after chunk" }),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpStream},
        path::PathBuf,
        sync::{Arc, Mutex},
        time::Instant,
    };

    use image::{Rgb, RgbImage};
    use serde_json::{Map, Value, json};

    use super::{
        DEFAULT_PORT, LiveTools, MAX_BODY_BYTES, McpRouter, PortConfig, ToolOutput, ToolProvider,
        host_allowed, origin_allowed, start,
    };
    use crate::{
        live::{
            CaptureBackend, CaptureSource, DataCounts, FrameMeta, FrameSource, LiveObservation,
            LiveState, OverlayComposition, OverlayCompositor, RecognitionDiagnostics,
            WindowCaptureError, WindowSource,
        },
        watch::{Place, Screen, Status},
    };

    struct FakeFrames(Mutex<Option<RgbImage>>);

    impl FrameSource for FakeFrames {
        fn capture_game(&self) -> Result<Option<RgbImage>, String> {
            Ok(self.0.lock().expect("lock fake frames").clone())
        }

        fn has_frame(&self) -> bool {
            self.0.lock().expect("lock fake frames").is_some()
        }
    }

    struct FakeWindow(Mutex<Result<RgbImage, WindowCaptureError>>);

    impl WindowSource for FakeWindow {
        fn capture_window(&self, _hwnd: Option<isize>) -> Result<RgbImage, WindowCaptureError> {
            self.0.lock().expect("lock fake window").clone()
        }
    }

    struct StripeOverlay;

    impl OverlayCompositor for StripeOverlay {
        fn is_active(&self) -> bool {
            true
        }

        fn composite(&self, base: &RgbImage, _obs: &LiveObservation) -> OverlayComposition {
            let mut img = base.clone();
            let (w, h) = img.dimensions();
            for y in 0..h.min(40) {
                for x in 0..w.min(120) {
                    img.put_pixel(x, y, Rgb([240, 200, 40]));
                }
            }
            OverlayComposition {
                image: img,
                overlay_active: true,
                overlay_meta: Some(json!({ "mark_count": 1 })),
            }
        }
    }

    struct EchoProvider;

    impl ToolProvider for EchoProvider {
        fn list_tools(&self) -> Vec<Value> {
            vec![json!({
                "name": "echo_test",
                "description": "echoes payload for router extensibility test",
                "inputSchema": { "type": "object", "properties": {} },
            })]
        }

        fn call_tool(&self, name: &str, arguments: &Map<String, Value>) -> Option<ToolOutput> {
            (name == "echo_test").then(|| ToolOutput::json(&Value::Object(arguments.clone())))
        }
    }

    fn send_raw_http(addr: SocketAddr, request: &str) -> (u16, String, Vec<u8>) {
        let mut stream = TcpStream::connect(addr).expect("connect to test http mcp");
        stream
            .write_all(request.as_bytes())
            .expect("write raw http request");
        stream.flush().expect("flush raw http request");
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .expect("read raw http response");
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP response delimiter");
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let status = head
            .lines()
            .next()
            .expect("status line")
            .split_whitespace()
            .nth(1)
            .expect("status code token")
            .parse::<u16>()
            .expect("numeric status code");
        (status, head, raw[split + 4..].to_vec())
    }

    fn post_mcp(
        addr: SocketAddr,
        content_type: &str,
        origin: Option<&str>,
        host: Option<&str>,
        body: &str,
    ) -> (u16, Value) {
        let host_val = host.map_or_else(|| addr.to_string(), str::to_owned);
        let mut req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {host_val}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(origin) = origin {
            req.push_str("Origin: ");
            req.push_str(origin);
            req.push_str("\r\n");
        }
        req.push_str("\r\n");
        req.push_str(body);
        let (status, _, bytes) = send_raw_http(addr, &req);
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    fn rpc_call(addr: SocketAddr, method: &str, params: &Value) -> Value {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let (status, body) = post_mcp(
            addr,
            "application/json; charset=utf-8",
            None,
            None,
            &msg.to_string(),
        );
        assert_eq!(status, 200, "unexpected HTTP status: {body}");
        assert_eq!(body["jsonrpc"], "2.0", "jsonrpc version is 2.0");
        assert_eq!(body["id"], 1, "jsonrpc id echoes request");
        body
    }

    fn parse_text_content(res: &Value, index: usize) -> Value {
        let text = res["result"]["content"][index]["text"]
            .as_str()
            .expect("text content block");
        serde_json::from_str(text).expect("valid json in text content")
    }

    fn test_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bluearchive-aoi-http-mcp-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn port_config_parses_default_ephemeral_custom_off_and_invalid() {
        assert_eq!(
            PortConfig::parse(None).expect("default port parses"),
            PortConfig::Port(DEFAULT_PORT),
            "unset env resolves to default port 4731"
        );
        assert_eq!(
            PortConfig::parse(Some("")).expect("empty port parses"),
            PortConfig::Port(DEFAULT_PORT),
            "empty env resolves to default port"
        );
        assert_eq!(
            PortConfig::parse(Some("0")).expect("ephemeral port parses"),
            PortConfig::Port(0),
            "port 0 requests ephemeral port"
        );
        assert_eq!(
            PortConfig::parse(Some("14731")).expect("custom port parses"),
            PortConfig::Port(14731),
            "custom numeric port parses"
        );
        for disabled in ["off", "OFF", "false", "disabled", "none"] {
            assert_eq!(
                PortConfig::parse(Some(disabled)).expect("disabled value parses"),
                PortConfig::Disabled,
                "disabled token {disabled} disables server"
            );
        }
        assert!(
            PortConfig::parse(Some("not-a-port")).is_err(),
            "non-numeric port is rejected"
        );
        assert!(
            PortConfig::parse(Some("70000")).is_err(),
            "out-of-range port is rejected"
        );
    }

    #[test]
    fn origin_and_host_allow_only_loopback() {
        for ok in [
            "http://127.0.0.1",
            "http://127.0.0.1:4731",
            "http://localhost",
            "http://localhost:5173",
        ] {
            assert!(origin_allowed(ok), "origin should be allowed: {ok}");
        }
        for bad in [
            "https://example.com",
            "http://example.com",
            "http://192.168.1.5:4731",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com:4731",
            "http://localhost:4731/path",
            "http://localhost:",
            "https://localhost:4731",
            "null",
        ] {
            assert!(!origin_allowed(bad), "origin should be rejected: {bad}");
        }
        assert!(
            host_allowed("127.0.0.1:4731"),
            "loopback IPv4 with port allowed"
        );
        assert!(
            host_allowed("localhost:4731"),
            "localhost with port allowed"
        );
        assert!(host_allowed("localhost"), "bare localhost allowed");
        assert!(!host_allowed("evil.com:4731"), "foreign host rejected");
        assert!(
            !host_allowed("127.0.0.1.evil.com:4731"),
            "lookalike loopback subdomain rejected"
        );
    }

    #[test]
    fn http_mcp_protocol_handshake_and_chunked_requests() {
        let live = LiveState::new();
        let router = Arc::new(McpRouter::new().with_provider(Arc::new(LiveTools::new(live))));
        let server = start(PortConfig::Port(0), router)
            .expect("server starts")
            .expect("server handle present");
        let addr = server.addr();
        assert_eq!(addr.ip().to_string(), "127.0.0.1", "binds loopback only");

        let init = rpc_call(
            addr,
            "initialize",
            &json!({ "protocolVersion": "2025-03-26" }),
        );
        assert_eq!(
            init["result"]["protocolVersion"], "2025-03-26",
            "negotiates requested supported version"
        );
        assert_eq!(
            init["result"]["serverInfo"]["name"], "bluearchive-aoi",
            "advertises bluearchive-aoi server name"
        );
        assert!(
            init["result"]["capabilities"]["tools"].is_object(),
            "advertises tools capability"
        );

        let init_new = rpc_call(
            addr,
            "initialize",
            &json!({ "protocolVersion": "1999-01-01" }),
        );
        assert_eq!(
            init_new["result"]["protocolVersion"], "2025-06-18",
            "unknown version falls back to newest"
        );

        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let (status, body) = post_mcp(addr, "application/json", None, None, &notif.to_string());
        assert_eq!(status, 202, "notifications return 202 Accepted");
        assert_eq!(body, Value::Null, "notification response body is empty");

        let list = rpc_call(addr, "tools/list", &json!({}));
        let tools = list["result"]["tools"].as_array().expect("tools array");
        let names: Vec<&str> = tools
            .iter()
            .map(|t| t["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            names,
            ["get_game_state", "capture_screenshot"],
            "built-in tools match contract"
        );

        let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
        let chunked_req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{ping}\r\n0\r\n\r\n",
            ping.len()
        );
        let (status, _, bytes) = send_raw_http(addr, &chunked_req);
        assert_eq!(status, 200, "chunked request succeeds");
        let parsed: Value = serde_json::from_slice(&bytes).expect("chunked response parses");
        assert_eq!(parsed["result"], json!({}), "chunked ping result matches");
    }

    #[test]
    fn http_mcp_security_guards_reject_invalid_requests() {
        let live = LiveState::new();
        let router = Arc::new(McpRouter::new().with_provider(Arc::new(LiveTools::new(live))));
        let server = start(PortConfig::Port(0), router)
            .expect("server starts")
            .expect("server handle present");
        let addr = server.addr();

        let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
        let (status, _) = post_mcp(addr, "text/plain", None, None, &ping);
        assert_eq!(status, 415, "non-JSON Content-Type rejected with 415");

        let (status, body) = post_mcp(
            addr,
            "application/json",
            Some("https://evil.example"),
            None,
            &ping,
        );
        assert_eq!(status, 403, "foreign Origin rejected with 403");
        assert_eq!(body["error"], "foreign_origin", "foreign_origin error code");

        let (status, body) = post_mcp(
            addr,
            "application/json",
            Some("http://localhost:5173"),
            None,
            &ping,
        );
        assert_eq!(status, 200, "loopback Origin allowed");
        assert_eq!(body["result"], json!({}), "ping succeeds");

        let (status, body) = post_mcp(
            addr,
            "application/json",
            None,
            Some("evil.example:4731"),
            &ping,
        );
        assert_eq!(status, 403, "foreign Host rejected with 403");
        assert_eq!(body["error"], "foreign_host", "foreign_host error code");

        let dup_host = format!(
            "POST /mcp HTTP/1.1\r\nHost: evil.example\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ping}",
            ping.len()
        );
        let (status, _, _) = send_raw_http(addr, &dup_host);
        assert_eq!(status, 400, "duplicate Host header rejected with 400");

        let huge_req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        let (status, _, _) = send_raw_http(addr, &huge_req);
        assert_eq!(status, 413, "oversized Content-Length rejected with 413");

        let get_req = format!("GET /mcp HTTP/1.1\r\nHost: {addr}\r\n\r\n");
        let (status, head, _) = send_raw_http(addr, &get_req);
        assert_eq!(status, 405, "GET /mcp rejected with 405");
        assert!(head.contains("Allow: POST"), "405 includes Allow: POST");

        let wrong_path = format!(
            "POST /other HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
        );
        let (status, _, _) = send_raw_http(addr, &wrong_path);
        assert_eq!(status, 404, "unknown path rejected with 404");

        let (status, body) = post_mcp(addr, "application/json", None, None, "{bad json");
        assert_eq!(status, 400, "malformed JSON returns 400");
        assert_eq!(body["error"]["code"], -32700, "JSON-RPC parse error code");
    }

    fn seed_shop_reading(live: &LiveState) {
        live.set_counts(DataCounts {
            items: 95,
            equipment: 64,
            shops: 4,
            students: 77,
            credits: Some(1_234_567),
        });
        live.record_frame(FrameMeta {
            source: CaptureSource::Window,
            origin: Some((120, 40)),
            size: (1920, 1080),
            in_front: true,
            backend: CaptureBackend::Gpu,
            frame_changed: true,
            now: Instant::now(),
        });
        live.set_status(Status::Reading {
            list: Screen::Shops,
            fps: 60.0,
            dropped: 0,
        });
        live.record_reading(
            Some(Screen::Shops),
            Some(Place::Shop("大決戦")),
            RecognitionDiagnostics {
                last_read_kind: "shop",
                last_shop_name: Some("大決戦"),
                last_shop_offers: Some(12),
                ..Default::default()
            },
        );
    }

    #[test]
    fn live_tools_report_game_state_and_paused_lifecycle() {
        let frames = Arc::new(FakeFrames(Mutex::new(None)));
        let live = LiveState::new().with_frame_source(frames.clone());
        let router =
            Arc::new(McpRouter::new().with_provider(Arc::new(LiveTools::new(live.clone()))));
        let server = start(PortConfig::Port(0), router)
            .expect("server starts")
            .expect("handle present");
        let addr = server.addr();

        let res = rpc_call(
            addr,
            "tools/call",
            &json!({ "name": "get_game_state", "arguments": {} }),
        );
        assert_eq!(res["result"]["isError"], false, "state call succeeds");
        let state = parse_text_content(&res, 0);
        assert_eq!(state["status"], "no_game", "initial status is no_game");
        assert_eq!(state["game_window"]["found"], false, "window not found");
        assert_eq!(state["game_window"]["source"], Value::Null, "source null");
        assert_eq!(
            state["game_window"]["frame_available"], false,
            "no frame available"
        );

        let missing = rpc_call(
            addr,
            "tools/call",
            &json!({ "name": "capture_screenshot", "arguments": { "target": "game" } }),
        );
        assert_eq!(
            missing["result"]["isError"], true,
            "missing frame is tool error"
        );
        let missing_err = parse_text_content(&missing, 0);
        assert_eq!(missing_err["error"], "no_game_frame", "no_game_frame code");
        assert_eq!(missing_err["status"], "no_game", "error includes status");

        *frames.0.lock().expect("lock frames") =
            Some(RgbImage::from_pixel(1920, 1080, Rgb([15, 25, 35])));
        seed_shop_reading(&live);

        let res = rpc_call(
            addr,
            "tools/call",
            &json!({ "name": "get_game_state", "arguments": {} }),
        );
        let state = parse_text_content(&res, 0);
        assert_eq!(state["status"], "reading", "status is reading");
        assert_eq!(state["game_window"]["source"], "window", "source window");
        assert_eq!(
            state["game_window"]["origin"],
            json!({ "x": 120, "y": 40 }),
            "origin matches"
        );
        assert_eq!(
            state["game_window"]["size"],
            json!({ "width": 1920, "height": 1080 }),
            "size matches"
        );
        assert_eq!(state["game_window"]["in_front"], true, "in_front is true");
        assert_eq!(state["game_window"]["backend"], "gpu", "backend is gpu");
        assert_eq!(state["screen"]["kind"], "shops", "screen kind is shops");
        assert_eq!(state["place"]["name"], "大決戦", "place name matches");
        assert_eq!(state["counts"]["items"], 95, "items count matches");
        assert_eq!(
            state["diagnostics"]["last_shop_offers"], 12,
            "shop offers diagnostic matches"
        );

        live.set_paused(true);
        let paused_res = rpc_call(
            addr,
            "tools/call",
            &json!({ "name": "get_game_state", "arguments": {} }),
        );
        let paused_state = parse_text_content(&paused_res, 0);
        assert_eq!(paused_state["status"], "paused", "paused status reported");
        assert_eq!(paused_state["paused"], true, "paused flag is true");
    }

    #[test]
    fn live_tools_capture_game_and_overlay_inline() {
        let base_frame = RgbImage::from_pixel(1920, 1080, Rgb([15, 25, 35]));
        let frames = Arc::new(FakeFrames(Mutex::new(Some(base_frame))));
        let live = LiveState::new().with_frame_source(frames);
        let router =
            Arc::new(McpRouter::new().with_provider(Arc::new(LiveTools::new(live.clone()))));
        let server = start(PortConfig::Port(0), router)
            .expect("server starts")
            .expect("handle present");
        let addr = server.addr();

        let game_shot = rpc_call(
            addr,
            "tools/call",
            &json!({
                "name": "capture_screenshot",
                "arguments": { "target": "game", "output": "inline", "format": "png", "max_width": 640 }
            }),
        );
        assert_eq!(game_shot["result"]["isError"], false, "game shot succeeds");
        assert_eq!(
            game_shot["result"]["content"][0]["type"], "image",
            "first block is image"
        );
        let game_b64 = game_shot["result"]["content"][0]["data"]
            .as_str()
            .expect("base64 string");
        let meta = parse_text_content(&game_shot, 1);
        assert_eq!(meta["width"], 640, "resized width is 640");
        assert_eq!(meta["height"], 360, "resized height preserves 16:9");
        assert_eq!(meta["original_width"], 1920, "original width reported");
        assert_eq!(meta["overlay_active"], false, "game target has no overlay");

        let overlay_plain = rpc_call(
            addr,
            "tools/call",
            &json!({
                "name": "capture_screenshot",
                "arguments": { "target": "overlay", "output": "inline", "format": "png", "max_width": 640 }
            }),
        );
        assert_eq!(
            overlay_plain["result"]["isError"], false,
            "overlay fallback succeeds"
        );
        assert_eq!(
            overlay_plain["result"]["content"][0]["data"]
                .as_str()
                .expect("overlay fallback base64"),
            game_b64,
            "without compositor, overlay target matches raw game frame"
        );
        assert_eq!(
            parse_text_content(&overlay_plain, 1)["overlay_active"],
            false,
            "metadata indicates overlay_active: false when unset"
        );

        live.set_overlay_compositor(Some(Arc::new(StripeOverlay)));
        let overlay_active = rpc_call(
            addr,
            "tools/call",
            &json!({
                "name": "capture_screenshot",
                "arguments": { "target": "overlay", "output": "inline", "format": "png", "max_width": 640 }
            }),
        );
        assert_eq!(
            overlay_active["result"]["isError"], false,
            "composited overlay succeeds"
        );
        assert_ne!(
            overlay_active["result"]["content"][0]["data"]
                .as_str()
                .expect("composited base64"),
            game_b64,
            "custom overlay compositor visibly modifies screenshot"
        );
        let active_meta = parse_text_content(&overlay_active, 1);
        assert_eq!(
            active_meta["overlay_active"], true,
            "metadata indicates overlay_active: true"
        );
        assert_eq!(
            active_meta["overlay"]["mark_count"], 1,
            "overlay_meta propagated"
        );
    }

    #[test]
    fn live_tools_capture_overlay_to_temp_jpeg_file() {
        let base_frame = RgbImage::from_pixel(640, 360, Rgb([15, 25, 35]));
        let frames = Arc::new(FakeFrames(Mutex::new(Some(base_frame))));
        let live = LiveState::new()
            .with_frame_source(frames)
            .with_overlay_compositor(Arc::new(StripeOverlay));
        let dir = test_temp_dir("capture");
        let tools = LiveTools::new(live).with_screenshot_dir(dir.clone());
        let router = Arc::new(McpRouter::new().with_provider(Arc::new(tools)));
        let server = start(PortConfig::Port(0), router)
            .expect("server starts")
            .expect("handle present");
        let addr = server.addr();

        let file_shot = rpc_call(
            addr,
            "tools/call",
            &json!({
                "name": "capture_screenshot",
                "arguments": { "target": "overlay", "output": "file", "format": "jpeg" }
            }),
        );
        assert_eq!(file_shot["result"]["isError"], false, "file shot succeeds");
        let file_meta = parse_text_content(&file_shot, 0);
        assert_eq!(file_meta["format"], "jpeg", "jpeg format reported");
        assert_eq!(
            file_meta["overlay_active"], true,
            "file output preserves overlay_active"
        );
        let saved_path = PathBuf::from(file_meta["path"].as_str().expect("saved path"));
        assert!(
            saved_path.starts_with(&dir),
            "saved path stays inside configured temp directory"
        );
        let saved_bytes = std::fs::read(&saved_path).expect("saved jpeg readable");
        assert!(
            saved_bytes.starts_with(&[0xff, 0xd8, 0xff]),
            "saved file is valid JPEG"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_tools_capture_window_and_validate_arguments() {
        let window_img = RgbImage::from_pixel(320, 240, Rgb([40, 80, 120]));
        let windows = Arc::new(FakeWindow(Mutex::new(Ok(window_img))));
        let live = LiveState::new().with_window_source(windows.clone());
        let router = Arc::new(McpRouter::new().with_provider(Arc::new(LiveTools::new(live))));
        let server = start(PortConfig::Port(0), router)
            .expect("server starts")
            .expect("handle present");
        let addr = server.addr();

        let win_shot = rpc_call(
            addr,
            "tools/call",
            &json!({ "name": "capture_screenshot", "arguments": { "target": "window" } }),
        );
        assert_eq!(
            win_shot["result"]["isError"], false,
            "window screenshot succeeds"
        );

        *windows.0.lock().expect("lock fake window") = Err(WindowCaptureError::Unavailable(
            "Aoi のウィンドウは最小化されています".to_owned(),
        ));
        let win_err = rpc_call(
            addr,
            "tools/call",
            &json!({ "name": "capture_screenshot", "arguments": { "target": "window" } }),
        );
        assert_eq!(
            win_err["result"]["isError"], true,
            "minimized window returns tool error"
        );
        assert_eq!(
            parse_text_content(&win_err, 0)["error"],
            "window_unavailable",
            "structured window_unavailable error code"
        );

        let bad_width = rpc_call(
            addr,
            "tools/call",
            &json!({ "name": "capture_screenshot", "arguments": { "max_width": 16 } }),
        );
        assert_eq!(
            bad_width["result"]["isError"], true,
            "too-small max_width rejected"
        );
        assert_eq!(
            parse_text_content(&bad_width, 0)["error"],
            "invalid_max_width",
            "invalid_max_width error code"
        );
    }

    #[test]
    fn mcp_router_supports_multiple_tool_providers() {
        let live = LiveState::new();
        let router = Arc::new(
            McpRouter::new()
                .with_provider(Arc::new(LiveTools::new(live)))
                .with_provider(Arc::new(EchoProvider)),
        );
        let server = start(PortConfig::Port(0), router)
            .expect("server starts")
            .expect("handle present");
        let addr = server.addr();

        let list = rpc_call(addr, "tools/list", &json!({}));
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            names,
            ["get_game_state", "capture_screenshot", "echo_test"],
            "router aggregates tools across providers"
        );

        let echoed = rpc_call(
            addr,
            "tools/call",
            &json!({ "name": "echo_test", "arguments": { "tab": "items" } }),
        );
        assert_eq!(
            echoed["result"]["isError"], false,
            "extension tool succeeds"
        );
        assert_eq!(
            parse_text_content(&echoed, 0)["tab"],
            "items",
            "extension tool receives arguments intact"
        );
    }
}
