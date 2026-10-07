//! 局域网文件传输模块 — PairDrop 生态兼容（webrtc-rs + WS 信令 + data-channel）
//!
//! 信令走 Pang Server 内置的 PairDrop 兼容端点（`/pairdrop/server`，自维护，
//! 不依赖 pairdrop.net）；数据面走 WebRTC DataChannel + PairDrop 消息协议，
//! 与浏览器/手机 PairDrop 页面（连同一 server）互通。
//! 替代原私有实现（mDNS 发现 + TCP 信令 + 私有二进制帧 0x01~0x10）。

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::AsyncReadExt;
use tokio::sync::oneshot;
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// PairDrop 官方 DataChannel 标签
const DC_LABEL: &str = "data-channel";
/// PairDrop 官方文件块大小（64KB = 64000 字节）
const CHUNK_SIZE: usize = 64000;
/// PairDrop 官方分区流控阈值（1MB）
const MAX_PARTITION_SIZE: u64 = 1_000_000;
/// ICE 连接超时（秒）
const ICE_TIMEOUT_SECS: u64 = 15;
/// 入站传输请求等待用户确认的时长（秒）。
/// 刻意小于发送侧的 30s：宁可主动回 `accepted:false`，也不要让对方干等到超时。
const INCOMING_REQUEST_TIMEOUT_SECS: u64 = 25;
/// 默认信令地址（Pang Server 内置 PairDrop 信令端点，含完整路径）
const DEFAULT_SIGNALING_ADDR: &str = "ws://127.0.0.1:5000/pairdrop/server";

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type WsSink = futures_util::stream::SplitSink<WsStream, WsMessage>;
type WsWriter = AsyncMutex<WsSink>;

// ---------------------------------------------------------------------------
// 前端序列化结构（字段名、类型完全兼容原实现；fingerprint 现为 PairDrop peerId）
// ---------------------------------------------------------------------------

/// 传输给前端的设备信息
#[derive(Clone, serde::Serialize)]
pub struct LanDevice {
    pub alias: String,
    pub fingerprint: String,
    pub ip: String,
    pub port: u16,
    pub protocol: String,
    pub device_type: String,
}

/// 接收服务状态（返回给前端）
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanReceiverStatus {
    pub running: bool,
    pub port: u16,
    pub save_dir: String,
    pub signaling_addr: String,
    pub auto_accept: bool,
}

/// 传输进度事件（发送给前端）
#[derive(Clone, serde::Serialize)]
pub struct LanTransferEvent {
    pub event_type: String,
    pub file_name: String,
    pub message: Option<String>,
}

/// 入站传输请求（发送给前端，供确认 UI 展示；`lan-transfer-request` 事件）
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanIncomingRequest {
    pub request_id: u64,
    /// 发送方 peerId（PairDrop 语义，即设备列表里的 fingerprint）
    pub peer_id: String,
    pub peer_name: String,
    pub total_size: u64,
    pub files: Vec<FileMeta>,
}

/// 等待用户确认的入站请求（只保留回执所需的最小状态）
struct PendingIncoming {
    request_id: u64,
    session: Arc<PeerSession>,
}

// ---------------------------------------------------------------------------
// 信令消息（Pang Server PairDrop 兼容端点，对齐官方 ws-server.js）
// 以下结构体/枚举为协议兼容而保留完整字段：serde 反序列化需要按官方字段名
// 解析，即使当前实现不读取其中的部分字段。
// ---------------------------------------------------------------------------

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct WsConfig {
    rtc_config: serde_json::Value,
    ws_fallback: bool,
}

#[derive(Clone, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct PeerName {
    model: String,
    os: String,
    browser: String,
    #[serde(rename = "type")]
    device_type: String,
    device_name: String,
    display_name: String,
}

#[derive(Clone, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct PeerInfo {
    id: String,
    name: PeerName,
    rtc_supported: bool,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct SenderInfo {
    id: String,
    rtc_supported: bool,
}

#[derive(Deserialize, Debug)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[allow(dead_code)]
enum WsServerMessage {
    #[serde(rename = "ws-config")]
    WsConfig {
        #[serde(rename = "wsConfig")]
        ws_config: WsConfig,
    },
    #[serde(rename = "display-name")]
    DisplayName {
        #[serde(rename = "displayName")]
        display_name: String,
        #[serde(rename = "deviceName")]
        device_name: String,
        #[serde(rename = "peerId")]
        peer_id: String,
        #[serde(rename = "peerIdHash")]
        peer_id_hash: String,
    },
    Peers {
        peers: Vec<PeerInfo>,
        #[serde(rename = "roomType")]
        room_type: String,
        #[serde(rename = "roomId")]
        room_id: String,
    },
    #[serde(rename = "peer-joined")]
    PeerJoined {
        peer: PeerInfo,
        #[serde(rename = "roomType")]
        room_type: String,
        #[serde(rename = "roomId")]
        room_id: String,
    },
    #[serde(rename = "peer-left")]
    PeerLeft {
        #[serde(rename = "peerId")]
        peer_id: String,
        #[serde(rename = "roomType")]
        room_type: String,
        #[serde(rename = "roomId")]
        room_id: String,
        disconnect: bool,
    },
    Signal {
        to: String,
        sender: SenderInfo,
        sdp: Option<serde_json::Value>,
        ice: Option<serde_json::Value>,
    },
    Ping,
}

// ---------------------------------------------------------------------------
// 数据面消息（PairDrop DataChannel 协议，对齐官方 network.js）
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FileMeta {
    name: String,
    mime: String,
    size: u64,
}

/// DataChannel 上的 JSON 消息（二进制块不走此枚举，直接写盘）
#[derive(Deserialize, Debug)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[allow(dead_code)]
enum DcMessage {
    Request {
        header: Vec<FileMeta>,
        #[serde(rename = "totalSize")]
        total_size: u64,
        #[serde(rename = "imagesOnly")]
        images_only: bool,
        #[serde(rename = "thumbnailDataUrl")]
        thumbnail_data_url: String,
    },
    Header {
        size: u64,
        name: String,
        mime: String,
    },
    Partition {
        offset: u64,
    },
    #[serde(rename = "partition-received")]
    PartitionReceived {
        offset: u64,
    },
    Progress {
        progress: f64,
    },
    #[serde(rename = "files-transfer-response")]
    FilesTransferResponse {
        accepted: bool,
    },
    #[serde(rename = "file-transfer-complete")]
    FileTransferComplete,
    Text {
        text: String,
    },
    #[serde(rename = "message-transfer-complete")]
    MessageTransferComplete,
}

/// 正在接收的文件写入状态
struct FileReceiveState {
    name: String,
    size: u64,
    received: u64,
    writer: std::io::BufWriter<std::fs::File>,
    tmp_path: PathBuf,
    base_dir: PathBuf,
}

impl FileReceiveState {
    fn new(base_dir: &Path, file_name: String, file_size: u64) -> std::io::Result<Self> {
        let tmp_name = format!(".part-{}-{}", Uuid::new_v4().simple(), file_name);
        let tmp_path = base_dir.join(&tmp_name);
        let file = std::fs::File::create(&tmp_path)?;

        Ok(Self {
            name: file_name,
            size: file_size,
            received: 0,
            writer: std::io::BufWriter::new(file),
            tmp_path,
            base_dir: base_dir.to_path_buf(),
        })
    }

    /// 落盘目标名：重名时自动加序号，绝不覆盖已有文件
    ///
    /// 在**收完时**才计算，而不是建临时文件时：一次大文件传输可能耗时几十秒，
    /// 期间同目录很可能又收到同名文件，那时再避让才准确。
    fn resolve_target(&self) -> Result<PathBuf, String> {
        unique_path(&self.base_dir, &self.name)
            .ok_or_else(|| format!("同名文件过多，无法落盘: {}", self.name))
    }
}

/// 一个远端 Peer 的 WebRTC 会话（含发送/接收侧共享状态）
struct PeerSession {
    #[allow(dead_code)]
    peer_id: String,
    pc: Arc<RTCPeerConnection>,
    dc: AsyncMutex<Option<Arc<RTCDataChannel>>>,
    #[allow(dead_code)]
    is_caller: bool,
    display_name: String,
    device_type: String,
    // 接收侧：当前文件写入状态
    recv_state: AsyncMutex<Option<FileReceiveState>>,
    // 发送侧等待通道（按协议同一 Peer 同时只允许一个进行中的请求）
    dc_open: AsyncMutex<Option<tokio::sync::mpsc::Receiver<()>>>,
    accept_tx: AsyncMutex<Option<oneshot::Sender<bool>>>,
    partition_tx: AsyncMutex<Option<oneshot::Sender<()>>>,
    file_done_tx: AsyncMutex<Option<oneshot::Sender<()>>>,
    text_done_tx: AsyncMutex<Option<oneshot::Sender<()>>>,
}

/// 待发送文件（发送时分块读取，避免把大文件整体载入内存）
struct SendFile {
    path: PathBuf,
    name: String,
    size: u64,
    mime: String,
}

// ---------------------------------------------------------------------------
// 全局共享状态（WS 循环任务与 Tauri Command 共用）
// ---------------------------------------------------------------------------

struct LanTransferShared {
    // 信令
    signaling_addr: Mutex<String>,
    ws_writer: AsyncMutex<Option<Arc<WsWriter>>>,
    ws_task: AsyncMutex<Option<tokio::task::JoinHandle<()>>>,
    ws_shutdown: AsyncMutex<Option<oneshot::Sender<()>>>,
    // 对端会话与设备列表
    peers: Mutex<HashMap<String, Arc<PeerSession>>>,
    devices: Mutex<Vec<LanDevice>>,
    // 自身身份（来自服务端 display-name）
    my_peer_id: Mutex<Option<String>>,
    my_display_name: Mutex<Option<String>>,
    // 配置
    save_dir: Mutex<PathBuf>,
    auto_accept: Mutex<bool>,
    running: Mutex<bool>,
    // 入站请求确认（auto_accept 关闭时交给前端，同一时刻只保留一个）
    pending_incoming: Mutex<Option<PendingIncoming>>,
    next_request_id: AtomicU64,
    // 事件发射
    app: AppHandle,
}

impl LanTransferShared {
    fn save_dir_str(&self) -> String {
        self.save_dir.lock().unwrap().to_string_lossy().to_string()
    }

    /// 通过 WS 信令发送 JSON
    async fn send_ws_raw(&self, value: &serde_json::Value) -> Result<(), String> {
        let writer_guard = self.ws_writer.lock().await;
        let Some(writer) = writer_guard.as_ref() else {
            return Err("信令未连接".to_string());
        };
        let mut w = writer.lock().await;
        let s = serde_json::to_string(value).map_err(|e| format!("序列化信令失败: {e}"))?;
        w.send(WsMessage::Text(s))
            .await
            .map_err(|e| format!("发送信令失败: {e}"))
    }
}

/// Tauri 管理状态
pub struct LanTransferState {
    shared: Arc<LanTransferShared>,
}

impl LanTransferState {
    pub fn new(app_handle: &AppHandle, alias: String) -> Self {
        // 持久化配置（state.json，key 前缀 lan_）；缺失时用默认值
        let (persisted_addr, persisted_auto, persisted_dir) = app_handle
            .try_state::<crate::pang_pet_home::PangPetHome>()
            .map(|home| {
                (
                    home.lan_setting("lan_signaling_addr"),
                    home.lan_setting("lan_auto_accept"),
                    home.lan_setting("lan_save_dir"),
                )
            })
            .unwrap_or((None, None, None));

        let default_save_dir = app_handle
            .path()
            .app_data_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("lan_received");

        let save_dir = persisted_dir
            .and_then(|v| v.as_str().map(PathBuf::from))
            .unwrap_or(default_save_dir);
        let _ = std::fs::create_dir_all(&save_dir);
        let signaling_addr = persisted_addr
            .and_then(|v| v.as_str().map(String::from))
            .filter(|s| s.starts_with("ws://") || s.starts_with("wss://"))
            .unwrap_or_else(|| DEFAULT_SIGNALING_ADDR.to_string());
        let auto_accept = persisted_auto.and_then(|v| v.as_bool()).unwrap_or(false);

        // alias 在 PairDrop 协议下不再使用（设备名由服务端 display-name 下发），保留参数兼容调用方
        let _ = alias;

        let shared = Arc::new(LanTransferShared {
            signaling_addr: Mutex::new(signaling_addr),
            ws_writer: AsyncMutex::new(None),
            ws_task: AsyncMutex::new(None),
            ws_shutdown: AsyncMutex::new(None),
            peers: Mutex::new(HashMap::new()),
            devices: Mutex::new(Vec::new()),
            my_peer_id: Mutex::new(None),
            my_display_name: Mutex::new(None),
            save_dir: Mutex::new(save_dir),
            auto_accept: Mutex::new(auto_accept),
            running: Mutex::new(false),
            pending_incoming: Mutex::new(None),
            next_request_id: AtomicU64::new(1),
            app: app_handle.clone(),
        });

        Self { shared }
    }
}

// ---------------------------------------------------------------------------
// 路径安全（原实现保留：sanitize / unique / atomic）
// ---------------------------------------------------------------------------

/// Windows 保留设备名：这些名字即使带扩展名（如 `CON.txt`）也无法创建文件。
/// 大小写不敏感。
const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 取文件名主干部分用于比对保留名：`a.tar.gz` → `a.tar`，只比第一段。
fn windows_reserved_stem(name: &str) -> &str {
    match name.split_once('.') {
        Some((head, _)) => head,
        None => name,
    }
}

/// 路径安全校验：拒绝目录穿越、Windows 保留名与控制字符
///
/// 覆盖四类问题：
/// 1. 目录穿越：`..`、`/`、`\` 一律拒绝。
///    注意**不能**只靠 `Path::file_name()` 剥掉目录再检查——那样
///    `../../etc/passwd` 会被静默改写成 `passwd` 落盘，文件是安全了，
///    但用户拿到的是另一个名字，排查问题时完全对不上原始文件名。
/// 2. Windows 保留设备名 `CON` / `NUL` / `COM1`…：跨平台收发的文件在 Windows
///    上会创建失败，早点拒绝好过对端等一个永远不来的完成帧
/// 3. 控制字符（含 `NUL`、换行、零宽字符）：会撑坏日志与 UI 展示
/// 4. Windows 尾点/尾空格：系统会静默裁掉，导致 `a.txt.` 与 `a.txt` 撞车
fn sanitize_filename(raw: &str) -> Option<String> {
    // 先按原始串判定，不做路径归一化
    if raw.is_empty()
        || raw.len() > 255
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains("..")
    {
        return None;
    }
    // 纯文件名路径下 `file_name()` 不应改变内容；变了说明有意外形态
    let name = Path::new(raw).file_name()?.to_str()?.to_string();
    if name != raw {
        return None;
    }
    // 控制字符 / 格式字符一律拒绝（0x00-0x1F、0x7F，以及零宽与方向控制）
    if name.chars().any(|c| {
        c.is_control()
            || matches!(c,
                '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}')
    }) {
        return None;
    }
    // Windows 尾部点/空格会被系统静默裁掉，`a.txt.` 与 `a.txt` 会撞车
    if name.ends_with('.') || name.ends_with(' ') {
        return None;
    }
    let upper = name.to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&windows_reserved_stem(&upper)) {
        return None;
    }
    Some(name)
}

/// 重名处理：目标已存在时在扩展名前追加 `-1` / `-2`…，绝不静默覆盖
///
/// 命名规则：`a.txt` → `a-1.txt`，`a.tar.gz` → `a.tar-1.gz`，`README` → `README-1`。
/// 返回 `None` 表示在 1000 次内找不到可用名（目录里同名文件太多）。
fn unique_path(base_dir: &Path, safe_name: &str) -> Option<PathBuf> {
    let candidate = base_dir.join(safe_name);
    if !candidate.exists() {
        return Some(candidate);
    }
    let (stem, ext) = match safe_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (safe_name, String::new()),
    };
    for n in 1..1000 {
        let name = format!("{stem}-{n}{ext}");
        let candidate = base_dir.join(&name);
        if !candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// 原子写入文件：先写临时 .part-{uuid} 文件，完成后 rename 到目标
fn atomic_write(base_dir: &Path, filename: &str, data: &[u8]) -> Result<PathBuf, String> {
    let safe_name =
        sanitize_filename(filename).ok_or_else(|| format!("文件名不合法: {filename}"))?;
    let target = unique_path(base_dir, &safe_name)
        .ok_or_else(|| format!("同名文件过多，无法落盘: {safe_name}"))?;

    let tmp_name = format!(".part-{}-{}", Uuid::new_v4().simple(), safe_name);
    let tmp_path = base_dir.join(&tmp_name);

    std::fs::write(&tmp_path, data).map_err(|e| format!("写入临时文件失败: {e}"))?;
    std::fs::rename(&tmp_path, &target).map_err(|e| format!("原子写入 rename 失败: {e}"))?;

    Ok(target)
}

fn emit_lan_transfer_error(
    app: &AppHandle,
    file_name: impl Into<String>,
    message: impl Into<String>,
) {
    let _ = app.emit(
        "lan-transfer-event",
        LanTransferEvent {
            event_type: "error".into(),
            file_name: file_name.into(),
            message: Some(message.into()),
        },
    );
}

/// 开始增量接收文件（写入 .part 临时文件）
fn start_file_receive(
    base_dir: &Path,
    filename: &str,
    file_size: u64,
) -> Result<FileReceiveState, String> {
    let safe_name =
        sanitize_filename(filename).ok_or_else(|| format!("文件名不合法: {filename}"))?;
    FileReceiveState::new(base_dir, safe_name, file_size)
        .map_err(|e| format!("创建临时文件失败: {e}"))
}

/// 将接收完成文件从 .part 原子 rename 到最终路径
fn finish_file_receive(state: &mut FileReceiveState) -> Result<PathBuf, String> {
    state
        .writer
        .flush()
        .map_err(|e| format!("flush 失败: {e}"))?;
    let target = state.resolve_target()?;
    std::fs::rename(&state.tmp_path, &target).map_err(|e| format!("文件完成 rename 失败: {e}"))?;
    Ok(target)
}

// ---------------------------------------------------------------------------
// 信令构建 / 发送
// ---------------------------------------------------------------------------

/// 构造 signal 消息（SDP）
fn sdp_signal(peer_id: &str, desc: &RTCSessionDescription) -> serde_json::Value {
    json!({
        "type": "signal",
        "to": peer_id,
        "roomType": "ip",
        "roomId": "ip",
        "sdp": serde_json::to_value(desc).unwrap_or(json!(null)),
    })
}

/// 构造 signal 消息（ICE candidate）
fn ice_signal(c: Option<RTCIceCandidate>, peer_id: &str) -> Option<serde_json::Value> {
    let c = c?;
    let init = c.to_json().ok()?;
    Some(json!({
        "type": "signal",
        "to": peer_id,
        "roomType": "ip",
        "roomId": "ip",
        "ice": serde_json::to_value(init).ok()?,
    }))
}

/// 通过 DataChannel 发送 JSON 文本
async fn send_json(dc: &RTCDataChannel, value: &serde_json::Value) -> Result<(), String> {
    let s = serde_json::to_string(value).map_err(|e| format!("序列化消息失败: {e}"))?;
    let _ = dc
        .send(&bytes::Bytes::from(s))
        .await
        .map_err(|e| format!("发送消息失败: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Peer 会话：创建与 DataChannel 处理器
// ---------------------------------------------------------------------------

fn rtc_config() -> RTCConfiguration {
    RTCConfiguration {
        ice_servers: vec![RTCIceServer {
            urls: vec!["stun:stun.l.google.com:19302".to_string()],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// 创建到对端 peer_id 的 WebRTC 会话。
/// - caller=true：创建 DataChannel 并发 offer（对应收到 `peers` 列表中的设备）
/// - caller=false：仅注册 on_data_channel，等对端 offer（对应收到 `peer-joined`）
async fn create_peer_session(
    shared: Arc<LanTransferShared>,
    peer: PeerInfo,
    is_caller: bool,
) -> Result<Arc<PeerSession>, String> {
    let api = APIBuilder::new().build();
    let pc = api
        .new_peer_connection(rtc_config())
        .await
        .map_err(|e| format!("创建 PeerConnection 失败: {e}"))?;
    let pc = Arc::new(pc);

    let session = Arc::new(PeerSession {
        peer_id: peer.id.clone(),
        pc: Arc::clone(&pc),
        dc: AsyncMutex::new(None),
        is_caller,
        display_name: peer.name.display_name.clone(),
        device_type: peer.name.device_type.clone(),
        recv_state: AsyncMutex::new(None),
        dc_open: AsyncMutex::new(None),
        accept_tx: AsyncMutex::new(None),
        partition_tx: AsyncMutex::new(None),
        file_done_tx: AsyncMutex::new(None),
        text_done_tx: AsyncMutex::new(None),
    });

    // ICE candidate → 信令
    {
        let shared_ice = Arc::clone(&shared);
        let pid = peer.id.clone();
        pc.on_ice_candidate(Box::new(move |candidate: Option<RTCIceCandidate>| {
            let s = Arc::clone(&shared_ice);
            let pid = pid.clone();
            Box::pin(async move {
                if let Some(msg) = ice_signal(candidate, &pid) {
                    let _ = s.send_ws_raw(&msg).await;
                }
            })
        }));
    }

    // 接收方视角：对端创建 DataChannel
    {
        let session_dc = Arc::clone(&session);
        let shared_dc = Arc::clone(&shared);
        pc.on_data_channel(Box::new(move |dc: Arc<RTCDataChannel>| {
            let s = Arc::clone(&session_dc);
            let sh = Arc::clone(&shared_dc);
            Box::pin(async move {
                *s.dc.lock().await = Some(Arc::clone(&dc));
                install_dc_handlers(s, sh, dc).await;
            })
        }));
    }

    // 连接状态变化：失败/关闭时清理会话
    {
        let shared_state = Arc::clone(&shared);
        let pid = peer.id.clone();
        pc.on_peer_connection_state_change(Box::new(move |state: RTCPeerConnectionState| {
            let s = Arc::clone(&shared_state);
            let pid = pid.clone();
            Box::pin(async move {
                if matches!(
                    state,
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
                ) {
                    crate::plog!("[LAN] 与 {} 的连接状态异常: {:?}", pid, state);
                    s.peers.lock().unwrap().remove(&pid);
                }
            })
        }));
    }

    if is_caller {
        // caller：创建 DataChannel 并发起 offer
        let dc = pc
            .create_data_channel(DC_LABEL, None)
            .await
            .map_err(|e| format!("创建 DataChannel 失败: {e}"))?;
        *session.dc.lock().await = Some(Arc::clone(&dc));

        let (open_tx, open_rx) = tokio::sync::mpsc::channel(1);
        *session.dc_open.lock().await = Some(open_rx);
        dc.on_open(Box::new(move || {
            let tx = open_tx.clone();
            Box::pin(async move {
                let _ = tx.send(()).await;
            })
        }));

        install_dc_handlers(Arc::clone(&session), Arc::clone(&shared), Arc::clone(&dc)).await;

        let offer = pc
            .create_offer(None)
            .await
            .map_err(|e| format!("创建 SDP offer 失败: {e}"))?;
        pc.set_local_description(offer.clone())
            .await
            .map_err(|e| format!("设置本地 SDP 失败: {e}"))?;
        shared
            .send_ws_raw(&sdp_signal(&peer.id, &offer))
            .await
            .map_err(|e| format!("发送 SDP offer 失败: {e}"))?;
        crate::plog!("[LAN] 已向 {} 发起连接（caller）", peer.id);
    } else {
        crate::plog!("[LAN] 等待 {} 的连接（receiver）", peer.id);
    }

    Ok(session)
}

/// 注册 DataChannel 的消息/关闭处理器（PairDrop 数据面协议）
async fn install_dc_handlers(
    session: Arc<PeerSession>,
    shared: Arc<LanTransferShared>,
    dc: Arc<RTCDataChannel>,
) {
    // 提前关闭：清理未完成文件
    {
        let s_close = Arc::clone(&session);
        dc.on_close(Box::new(move || {
            let s = Arc::clone(&s_close);
            Box::pin(async move {
                if let Some(state) = s.recv_state.lock().await.take() {
                    if state.received < state.size {
                        crate::plog!(
                            "[LAN] DataChannel 提前关闭，文件 {} 不完整 ({}/{})",
                            state.name,
                            state.received,
                            state.size
                        );
                        let _ = std::fs::remove_file(&state.tmp_path);
                    }
                }
            })
        }));
    }

    {
        let s_msg = Arc::clone(&session);
        let sh_msg = Arc::clone(&shared);
        dc.on_message(Box::new(move |msg: DataChannelMessage| {
            let s = Arc::clone(&s_msg);
            let sh = Arc::clone(&sh_msg);
            Box::pin(async move {
                if msg.is_string {
                    // JSON 控制消息
                    match serde_json::from_slice::<DcMessage>(&msg.data) {
                        Ok(dm) => handle_dc_json(s, sh, dm).await,
                        Err(e) => crate::plog!("[LAN] 解析消息失败: {}", e),
                    }
                } else {
                    // 原始二进制块
                    handle_dc_chunk(s, sh, &msg.data).await;
                }
            })
        }));
    }
}

/// 处理 DataChannel JSON 消息（接收侧 + 唤醒发送侧等待者）
async fn handle_dc_json(session: Arc<PeerSession>, shared: Arc<LanTransferShared>, dm: DcMessage) {
    let dc = session.dc.lock().await.clone();
    let Some(dc) = dc else { return };

    match dm {
        DcMessage::Request {
            header, total_size, ..
        } => {
            let names: Vec<&str> = header.iter().map(|h| h.name.as_str()).collect();
            crate::plog!("[LAN] 收到文件传输请求: {:?}", names);

            if *shared.auto_accept.lock().unwrap() {
                let _ = send_json(
                    &dc,
                    &json!({"type": "files-transfer-response", "accepted": true}),
                )
                .await;
                return;
            }

            // 自动接受关闭：交给前端弹确认，由 lan_respond_request 回传决定。
            // 在此之前不能回复 —— 直接回 accepted:false 等于永久拒收（默认值就是关闭）。
            let request_id = shared.next_request_id.fetch_add(1, Ordering::SeqCst);
            let payload = LanIncomingRequest {
                request_id,
                peer_id: session.peer_id.clone(),
                peer_name: session.display_name.clone(),
                total_size,
                files: header.clone(),
            };
            // 同一时刻只保留一个待确认请求：后来的覆盖先前的（先前的发送方会超时失败）
            *shared.pending_incoming.lock().unwrap() = Some(PendingIncoming {
                request_id,
                session: Arc::clone(&session),
            });
            let _ = shared.app.emit("lan-transfer-request", Some(payload));
            crate::plog!(
                "[LAN] 已向前端发起接收确认请求 #{}（{} 个文件）",
                request_id,
                header.len()
            );

            // 超时兜底：用户没理（窗口没打开等）时主动拒绝，避免发送方干等 30s 超时
            let s = Arc::clone(&shared);
            let sess = Arc::clone(&session);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(INCOMING_REQUEST_TIMEOUT_SECS)).await;
                // 只在仍是当前请求时接管（std MutexGuard 不能跨 await，故用块限定作用域）
                let still_pending = {
                    let mut slot = s.pending_incoming.lock().unwrap();
                    let matched = slot.as_ref().map(|p| p.request_id) == Some(request_id);
                    if matched {
                        *slot = None;
                    }
                    matched
                };
                if !still_pending {
                    return; // 已被用户处理或被更新的请求顶掉
                }
                crate::plog!("[LAN] 接收确认请求 #{} 超时未响应，已自动拒绝", request_id);
                let _ = s
                    .app
                    .emit("lan-transfer-request", Option::<LanIncomingRequest>::None);
                if let Some(dc) = sess.dc.lock().await.clone() {
                    let _ = send_json(
                        &dc,
                        &json!({"type": "files-transfer-response", "accepted": false}),
                    )
                    .await;
                }
            });
        }
        DcMessage::Header { size, name, mime } => {
            crate::plog!("[LAN] 收到文件头: {} ({} bytes, {})", name, size, mime);
            let save_dir = shared.save_dir.lock().unwrap().clone();
            match start_file_receive(&save_dir, &name, size) {
                Ok(state) => {
                    *session.recv_state.lock().await = Some(state);
                }
                Err(e) => {
                    crate::plog!("[LAN] 创建接收文件失败: {}", e);
                    emit_lan_transfer_error(
                        &shared.app,
                        name.clone(),
                        format!("接收文件失败：{e}"),
                    );
                }
            }
        }
        DcMessage::Partition { offset } => {
            // 立即回确认，不等待落盘
            let _ = send_json(
                &dc,
                &json!({"type": "partition-received", "offset": offset}),
            )
            .await;
        }
        DcMessage::FilesTransferResponse { accepted } => {
            if let Some(tx) = session.accept_tx.lock().await.take() {
                let _ = tx.send(accepted);
            } else {
                crate::plog!("[LAN] 收到 files-transfer-response 但无等待者（已超时或重复响应）");
            }
        }
        DcMessage::PartitionReceived { .. } => {
            // 分区确认：唤醒发送侧继续下一个分区
            if let Some(tx) = session.partition_tx.lock().await.take() {
                let _ = tx.send(());
            } else {
                crate::plog!("[LAN] 收到 partition-received 但无等待者（已超时或重复响应）");
            }
        }
        DcMessage::FileTransferComplete => {
            if let Some(tx) = session.file_done_tx.lock().await.take() {
                let _ = tx.send(());
            } else {
                crate::plog!("[LAN] 收到 file-transfer-complete 但无等待者（已超时或重复响应）");
            }
        }
        DcMessage::MessageTransferComplete => {
            if let Some(tx) = session.text_done_tx.lock().await.take() {
                let _ = tx.send(());
            } else {
                crate::plog!("[LAN] 收到 message-transfer-complete 但无等待者（已超时或重复响应）");
            }
        }
        DcMessage::Text { text } => {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(text.as_bytes())
                .unwrap_or_default();
            let text_str = String::from_utf8_lossy(&decoded).to_string();
            crate::plog!("[LAN] 收到文本消息 ({} bytes)", text_str.len());
            let save_dir = shared.save_dir.lock().unwrap().clone();
            match atomic_write(&save_dir, "message.txt", text_str.as_bytes()) {
                Ok(p) => {
                    let _ = shared.app.emit(
                        "lan-transfer-event",
                        LanTransferEvent {
                            event_type: "received".into(),
                            file_name: "message.txt".into(),
                            message: Some(format!("已接收文本消息 → {}", p.display())),
                        },
                    );
                }
                Err(e) => {
                    crate::plog!("[LAN] 文本消息保存失败: {}", e);
                }
            }
            let _ = send_json(&dc, &json!({"type": "message-transfer-complete"})).await;
        }
        _ => {
            // PartitionReceived / Progress：发送侧由通道处理，接收侧忽略
        }
    }
}

/// 处理 DataChannel 原始二进制块（写入当前接收文件）
async fn handle_dc_chunk(session: Arc<PeerSession>, shared: Arc<LanTransferShared>, data: &[u8]) {
    let mut guard = session.recv_state.lock().await;
    let mut write_error: Option<(String, PathBuf, String)> = None;
    let mut completed: Option<FileReceiveState> = None;

    if let Some(state) = guard.as_mut() {
        if let Err(e) = state.writer.write_all(data) {
            write_error = Some((
                state.name.clone(),
                state.tmp_path.clone(),
                format!("写入接收文件失败: {e}"),
            ));
        } else {
            state.received += data.len() as u64;
            if state.received >= state.size {
                completed = guard.take();
            }
        }
    } else {
        crate::plog!("[LAN] 收到文件数据块但未初始化的接收状态");
    }

    if let Some((file_name, tmp_path, message)) = write_error {
        crate::plog!("[LAN] {}", message);
        let _ = std::fs::remove_file(&tmp_path);
        emit_lan_transfer_error(&shared.app, file_name, message);
        return;
    }

    if let Some(mut state) = completed {
        match finish_file_receive(&mut state) {
            Ok(saved_path) => {
                let saved_name = saved_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| state.name.clone());
                let renamed = saved_name != state.name;
                crate::plog!("[LAN] 文件接收完成: {} -> {}", state.name, saved_name);
                let _ = shared.app.emit(
                    "lan-transfer-event",
                    LanTransferEvent {
                        event_type: "received".into(),
                        file_name: saved_name.clone(),
                        message: Some(format!(
                            "已接收: {}{} ({:.1} KB)",
                            saved_name,
                            if renamed {
                                "（重名，已自动改名）"
                            } else {
                                ""
                            },
                            state.size as f64 / 1024.0
                        )),
                    },
                );
                // 通知发送方完成（PairDrop 协议）
                if let Some(dc) = session.dc.lock().await.clone() {
                    let _ = send_json(&dc, &json!({"type": "file-transfer-complete"})).await;
                }
            }
            Err(e) => {
                crate::plog!("[LAN] 文件完成失败: {}", e);
                let _ = std::fs::remove_file(&state.tmp_path);
                emit_lan_transfer_error(
                    &shared.app,
                    state.name.clone(),
                    format!("完成接收文件失败：{e}"),
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 信令连接与消息分发
// ---------------------------------------------------------------------------

/// 启动 WS 信令连接（幂等：已连接则直接返回）
async fn start_ws_task(shared: &Arc<LanTransferShared>) -> Result<(), String> {
    let mut guard = shared.ws_task.lock().await;
    if guard.is_some() {
        return Ok(());
    }
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let s = Arc::clone(shared);
    let handle = tokio::spawn(async move {
        ws_loop(s, shutdown_rx).await;
    });
    *guard = Some(handle);
    *shared.ws_shutdown.lock().await = Some(shutdown_tx);
    Ok(())
}

/// 把配置里的信令地址拼成完整 WS URL（带 `webrtc_supported=true`）。
///
/// 约定：配置值可以是完整端点（`ws://host:5000/pairdrop/server`，默认值即如此），
/// 也可以只写到主机（`ws://host:5000`）。已带路径时**只追加查询串**，否则补默认
/// 端点路径，避免拼出 `.../pairdrop/server/pairdrop/server` 这种重复路径。
fn signaling_ws_url(addr: &str) -> String {
    const SIGNALING_PATH: &str = "/pairdrop/server";

    let raw = addr.trim();
    let after_scheme = raw.find("://").map(|i| i + 3).unwrap_or(0);
    let rest = &raw[after_scheme..];
    // 只看 authority 之后的路径段（去掉查询串）判断配置是否已含端点路径
    let path = rest
        .find('/')
        .map(|i| rest[i..].split('?').next().unwrap_or(""))
        .unwrap_or("")
        .trim_matches('/');

    let base = if path.is_empty() {
        format!(
            "{}{}",
            raw.split('?').next().unwrap_or(raw).trim_end_matches('/'),
            SIGNALING_PATH
        )
    } else {
        raw.trim_end_matches('/').to_string()
    };
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{}{}webrtc_supported=true", base, sep)
}

/// WS 信令主循环：连接 → join-ip-room → 分发服务端消息 → 断开清理
async fn ws_loop(shared: Arc<LanTransferShared>, mut shutdown_rx: oneshot::Receiver<()>) {
    let addr = shared.signaling_addr.lock().unwrap().clone();
    let url = signaling_ws_url(&addr);
    crate::plog!("[LAN] 连接信令服务器: {}", url);

    match connect_async(&url).await {
        Ok((ws_stream, _)) => {
            let (write, mut read) = ws_stream.split();
            *shared.ws_writer.lock().await = Some(Arc::new(AsyncMutex::new(write)));
            *shared.running.lock().unwrap() = true;
            let _ = shared.send_ws_raw(&json!({"type": "join-ip-room"})).await;
            crate::plog!("[LAN] 信令已连接，已加入 IP 房间");

            loop {
                tokio::select! {
                    msg = read.next() => {
                        match msg {
                            Some(Ok(WsMessage::Text(t))) => {
                                handle_ws_text(&shared, &t).await;
                            }
                            Some(Ok(WsMessage::Close(_))) | None => break,
                            Some(Ok(WsMessage::Ping(_))) => {
                                // tungstenite 库自动回 Pong
                            }
                            Some(Err(e)) => {
                                crate::plog!("[LAN] WS 错误: {}", e);
                                break;
                            }
                            _ => {}
                        }
                    }
                    _ = &mut shutdown_rx => {
                        let _ = shared.send_ws_raw(&json!({"type": "disconnect"})).await;
                        break;
                    }
                }
            }
        }
        Err(e) => {
            crate::plog!("[LAN] 连接信令服务器失败: {}", e);
        }
    }

    // 清理
    *shared.ws_writer.lock().await = None;
    *shared.running.lock().unwrap() = false;
    let closed: Vec<Arc<PeerSession>> = shared
        .peers
        .lock()
        .unwrap()
        .drain()
        .map(|(_, s)| s)
        .collect();
    for s in closed {
        let _ = s.pc.close().await;
    }
    shared.devices.lock().unwrap().clear();
    *shared.ws_task.lock().await = None;
    crate::plog!("[LAN] 信令连接已断开，状态已清理");
}

/// 分发服务端 WS 消息
async fn handle_ws_text(shared: &Arc<LanTransferShared>, text: &str) {
    let msg: WsServerMessage = match serde_json::from_str(text) {
        Ok(m) => m,
        Err(e) => {
            crate::plog!("[LAN] 解析服务端消息失败: {}", e);
            return;
        }
    };

    match msg {
        WsServerMessage::WsConfig { .. } => {}
        WsServerMessage::DisplayName {
            display_name,
            peer_id,
            ..
        } => {
            *shared.my_display_name.lock().unwrap() = Some(display_name);
            *shared.my_peer_id.lock().unwrap() = Some(peer_id);
        }
        WsServerMessage::Peers { peers, .. } => {
            // 我在 peers 中看到对方 → 我是 caller
            for p in peers {
                upsert_peer(shared, p, true).await;
            }
            update_devices(shared);
        }
        WsServerMessage::PeerJoined { peer, .. } => {
            // 对方加入 → 我是 receiver
            upsert_peer(shared, peer, false).await;
            update_devices(shared);
        }
        WsServerMessage::PeerLeft { peer_id, .. } => {
            let s = shared.peers.lock().unwrap().remove(&peer_id);
            if let Some(s) = s {
                let _ = s.pc.close().await;
            }
            update_devices(shared);
            crate::plog!("[LAN] 设备离线: {}", peer_id);
        }
        WsServerMessage::Signal {
            sender, sdp, ice, ..
        } => {
            handle_peer_signal(shared, sender.id, sdp, ice).await;
        }
        WsServerMessage::Ping => {
            let _ = shared.send_ws_raw(&json!({"type": "pong"})).await;
        }
    }
}

/// 创建/复用对端会话（重复事件不重建）
async fn upsert_peer(shared: &Arc<LanTransferShared>, peer: PeerInfo, is_caller: bool) {
    if shared.peers.lock().unwrap().contains_key(&peer.id) {
        return;
    }
    match create_peer_session(Arc::clone(shared), peer.clone(), is_caller).await {
        Ok(s) => {
            shared.peers.lock().unwrap().insert(peer.id.clone(), s);
        }
        Err(e) => crate::plog!("[LAN] 创建对端会话失败 {}: {}", peer.id, e),
    }
}

/// 处理来自对端的 signal（offer/answer/ice）
async fn handle_peer_signal(
    shared: &Arc<LanTransferShared>,
    peer_id: String,
    sdp: Option<serde_json::Value>,
    ice: Option<serde_json::Value>,
) {
    let session = shared.peers.lock().unwrap().get(&peer_id).cloned();
    let Some(session) = session else {
        crate::plog!("[LAN] 收到未建立会话的 signal: {}", peer_id);
        return;
    };

    if let Some(sdp_val) = sdp {
        let sdp_type = sdp_val.get("type").and_then(|v| v.as_str());
        let sdp_str = sdp_val
            .get("sdp")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        match sdp_type {
            Some("offer") => {
                let offer = match RTCSessionDescription::offer(sdp_str.to_string()) {
                    Ok(d) => d,
                    Err(e) => {
                        crate::plog!("[LAN] 解析远端 offer 失败: {}", e);
                        return;
                    }
                };
                if let Err(e) = session.pc.set_remote_description(offer).await {
                    crate::plog!("[LAN] 设置远端 SDP 失败: {}", e);
                    return;
                }
                let answer = match session.pc.create_answer(None).await {
                    Ok(a) => a,
                    Err(e) => {
                        crate::plog!("[LAN] 创建 answer 失败: {}", e);
                        return;
                    }
                };
                if let Err(e) = session.pc.set_local_description(answer.clone()).await {
                    crate::plog!("[LAN] 设置本地 SDP 失败: {}", e);
                    return;
                }
                let _ = shared.send_ws_raw(&sdp_signal(&peer_id, &answer)).await;
                crate::plog!("[LAN] 已回复 answer 给 {}", peer_id);
            }
            Some("answer") => {
                let answer = match RTCSessionDescription::answer(sdp_str.to_string()) {
                    Ok(d) => d,
                    Err(e) => {
                        crate::plog!("[LAN] 解析远端 answer 失败: {}", e);
                        return;
                    }
                };
                if let Err(e) = session.pc.set_remote_description(answer).await {
                    crate::plog!("[LAN] 设置远端 answer 失败: {}", e);
                }
            }
            _ => {}
        }
    }

    if let Some(ice_val) = ice {
        match serde_json::from_value::<RTCIceCandidateInit>(ice_val) {
            Ok(init) => {
                if let Err(e) = session.pc.add_ice_candidate(init).await {
                    crate::plog!("[LAN] 添加 ICE candidate 失败: {}", e);
                }
            }
            Err(e) => crate::plog!("[LAN] 解析 ICE candidate 失败: {}", e),
        }
    }
}

/// 刷新前端设备列表（fingerprint = PairDrop peerId）
fn update_devices(shared: &Arc<LanTransferShared>) {
    let peers = shared.peers.lock().unwrap();
    let mut devices = Vec::with_capacity(peers.len());
    for (pid, s) in peers.iter() {
        devices.push(LanDevice {
            alias: s.display_name.clone(),
            fingerprint: pid.clone(),
            ip: String::new(),
            port: 0,
            protocol: "pairdrop".to_string(),
            device_type: s.device_type.clone(),
        });
    }
    drop(peers);
    *shared.devices.lock().unwrap() = devices;
    // P3 前端监听该事件刷新设备列表
    let _ = shared.app.emit("lan-devices-updated", ());
}

// ---------------------------------------------------------------------------
// 发送（文件 / 文本）
// ---------------------------------------------------------------------------

/// 发送一条会触发对端即时响应的消息，返回等待该响应的 receiver。
///
/// 顺序是这里的全部要点：**先把 sender 装进 slot，再发送**。
/// `dc.on_message` 回调跑在独立任务里，同机/LAN 场景下对方可能在 send 返回前就回包；
/// 装晚了响应会被 `handle_dc_json` 静默丢弃（`take()` 拿到 `None`），发送侧只剩超时。
async fn arm_and_send<T: Send>(
    slot: &AsyncMutex<Option<oneshot::Sender<T>>>,
    send: impl std::future::Future<Output = Result<(), String>>,
) -> Result<oneshot::Receiver<T>, String> {
    let (tx, rx) = oneshot::channel::<T>();
    *slot.lock().await = Some(tx);
    if let Err(e) = send.await {
        // 发送失败：撤掉通道，避免残留 sender 被后续响应误取
        slot.lock().await.take();
        return Err(e);
    }
    Ok(rx)
}

/// 发送多个文件（PairDrop request → accept → header → chunks → partition 流控）
async fn send_files(session: Arc<PeerSession>, files: Vec<SendFile>) -> Result<(), String> {
    let dc = session
        .dc
        .lock()
        .await
        .clone()
        .ok_or("DataChannel 未就绪")?;

    // 等待 DataChannel 打开
    if let Some(mut rx) = session.dc_open.lock().await.take() {
        tokio::time::timeout(Duration::from_secs(ICE_TIMEOUT_SECS), rx.recv())
            .await
            .map_err(|_| "DataChannel 打开超时".to_string())?;
    }

    // 1. request（响应通道由 arm_and_send 在发送前装好）
    let header: Vec<FileMeta> = files
        .iter()
        .map(|f| FileMeta {
            name: f.name.clone(),
            mime: f.mime.clone(),
            size: f.size,
        })
        .collect();
    let total_size: u64 = files.iter().map(|f| f.size).sum();
    let images_only = files.iter().all(|f| f.mime.starts_with("image/"));
    let accept_rx = arm_and_send(
        &session.accept_tx,
        send_json(
            &dc,
            &json!({
                "type": "request",
                "header": header,
                "totalSize": total_size,
                "imagesOnly": images_only,
                "thumbnailDataUrl": "",
            }),
        ),
    )
    .await?;

    // 2. 等待 files-transfer-response
    let accepted = tokio::time::timeout(Duration::from_secs(30), accept_rx)
        .await
        .map_err(|_| "等待接收方响应超时".to_string())?
        .map_err(|_| "接收方通道关闭".to_string())?;
    if !accepted {
        return Err("对方拒绝了传输".to_string());
    }

    // 3. 逐文件：header + 64KB 块 + 1MB 分区流控
    for f in &files {
        crate::plog!("[LAN] 开始发送文件: {}", f.name);
        let done_rx = arm_and_send(
            &session.file_done_tx,
            send_json(
                &dc,
                &json!({"type": "header", "size": f.size, "name": f.name, "mime": f.mime}),
            ),
        )
        .await?;

        let mut file = tokio::fs::File::open(&f.path)
            .await
            .map_err(|e| format!("打开文件失败 {}: {e}", f.path.display()))?;
        let mut buffer = vec![0_u8; CHUNK_SIZE];
        let mut offset: u64 = 0;
        let mut part_bytes: u64 = 0;
        while offset < f.size {
            let remaining = (f.size - offset).min(CHUNK_SIZE as u64) as usize;
            let read = file
                .read(&mut buffer[..remaining])
                .await
                .map_err(|e| format!("读取文件失败 {}: {e}", f.path.display()))?;
            if read == 0 {
                return Err(format!(
                    "发送期间文件变短: {}（预期 {} 字节，实际读取 {} 字节）",
                    f.path.display(),
                    f.size,
                    offset
                ));
            }
            dc.send(&bytes::Bytes::copy_from_slice(&buffer[..read]))
                .await
                .map_err(|e| format!("发送数据块失败: {e}"))?;
            offset += read as u64;
            part_bytes += read as u64;

            // 每满 1MB 等待对端确认（PairDrop partition 流控）
            if part_bytes >= MAX_PARTITION_SIZE && offset < f.size {
                let part_rx = arm_and_send(
                    &session.partition_tx,
                    send_json(&dc, &json!({"type": "partition", "offset": offset})),
                )
                .await?;
                tokio::time::timeout(Duration::from_secs(30), part_rx)
                    .await
                    .map_err(|_| "等待分区确认超时".to_string())?
                    .map_err(|_| "接收方通道关闭".to_string())?;
                part_bytes = 0;
            }
        }

        // 4. 等待 file-transfer-complete
        tokio::time::timeout(Duration::from_secs(60), done_rx)
            .await
            .map_err(|_| "等待对方确认接收超时".to_string())?
            .map_err(|_| "接收方通道关闭".to_string())?;
        crate::plog!("[LAN] 文件发送完成: {}", f.name);
    }

    Ok(())
}

/// 发送文本（PairDrop text: base64）
async fn send_text(session: Arc<PeerSession>, text: &str) -> Result<(), String> {
    let dc = session
        .dc
        .lock()
        .await
        .clone()
        .ok_or("DataChannel 未就绪")?;

    if let Some(mut rx) = session.dc_open.lock().await.take() {
        tokio::time::timeout(Duration::from_secs(ICE_TIMEOUT_SECS), rx.recv())
            .await
            .map_err(|_| "DataChannel 打开超时".to_string())?;
    }

    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let done_rx = arm_and_send(
        &session.text_done_tx,
        send_json(&dc, &json!({"type": "text", "text": encoded})),
    )
    .await?;

    tokio::time::timeout(Duration::from_secs(30), done_rx)
        .await
        .map_err(|_| "等待对方确认超时".to_string())?
        .map_err(|_| "接收方通道关闭".to_string())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tauri Commands
// ---------------------------------------------------------------------------

/// 扫描局域网设备（返回当前信令房间内的设备列表；未连接则先建立连接）
#[tauri::command]
pub async fn lan_discover(
    state: tauri::State<'_, LanTransferState>,
) -> Result<Vec<LanDevice>, String> {
    let shared = Arc::clone(&state.shared);
    if !*shared.running.lock().unwrap() {
        start_ws_task(&shared).await?;
    }
    // 等首次 peers（最多 3 秒）
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let devices = shared.devices.lock().unwrap().clone();
        if !devices.is_empty() {
            return Ok(devices);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let devices = shared.devices.lock().unwrap().clone();
    Ok(devices)
}

/// 启动接收服务（连接自维护信令服务器并加入房间）
#[tauri::command]
pub async fn lan_start_receiver(
    state: tauri::State<'_, LanTransferState>,
) -> Result<LanReceiverStatus, String> {
    let shared = Arc::clone(&state.shared);
    if !*shared.running.lock().unwrap() {
        start_ws_task(&shared).await?;
    }
    let signaling_addr = shared.signaling_addr.lock().unwrap().clone();
    let auto_accept = *shared.auto_accept.lock().unwrap();
    Ok(LanReceiverStatus {
        running: true,
        port: 0,
        save_dir: shared.save_dir_str(),
        signaling_addr,
        auto_accept,
    })
}

/// 停止接收服务（断开信令连接）
#[tauri::command]
pub async fn lan_stop_receiver(state: tauri::State<'_, LanTransferState>) -> Result<(), String> {
    let shared = Arc::clone(&state.shared);
    // 断连后不会再有人回执，清掉待确认请求并让前端收起确认 UI
    if shared.pending_incoming.lock().unwrap().take().is_some() {
        let _ = shared
            .app
            .emit("lan-transfer-request", Option::<LanIncomingRequest>::None);
    }
    *shared.running.lock().unwrap() = false;
    if let Some(tx) = shared.ws_shutdown.lock().await.take() {
        let _ = tx.send(());
    }
    // 等任务自行清理（最多 3 秒）
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while shared.ws_task.lock().await.is_some() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if let Some(handle) = shared.ws_task.lock().await.take() {
        handle.abort();
    }
    crate::plog!("[LAN] 接收服务已停止");
    Ok(())
}

/// 获取当前接收服务状态
#[tauri::command]
pub fn lan_get_status(state: tauri::State<'_, LanTransferState>) -> LanReceiverStatus {
    let running = *state.shared.running.lock().unwrap();
    LanReceiverStatus {
        running,
        port: 0,
        save_dir: state.shared.save_dir_str(),
        signaling_addr: state.shared.signaling_addr.lock().unwrap().clone(),
        auto_accept: *state.shared.auto_accept.lock().unwrap(),
    }
}

/// 发送文件到指定设备（target_fingerprint = PairDrop peerId）
#[tauri::command]
pub async fn lan_send_file(
    state: tauri::State<'_, LanTransferState>,
    app: AppHandle,
    target_fingerprint: String,
    file_paths: Vec<String>,
) -> Result<(), String> {
    let shared = Arc::clone(&state.shared);
    let session = shared
        .peers
        .lock()
        .unwrap()
        .get(&target_fingerprint)
        .cloned()
        .ok_or_else(|| "未找到设备（信令未连接或对方不在线）".to_string())?;

    let mut files = Vec::with_capacity(file_paths.len());
    for path_str in &file_paths {
        let path = PathBuf::from(path_str);
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path_str.clone());
        let metadata = tokio::fs::metadata(&path)
            .await
            .map_err(|e| format!("读取文件信息失败 {path_str}: {e}"))?;
        if !metadata.is_file() {
            return Err(format!("发送路径不是普通文件: {path_str}"));
        }
        let size = metadata.len();
        let mime = mime_guess::from_path(&path).first_or_octet_stream();
        files.push(SendFile {
            path,
            name: file_name,
            size,
            mime: mime.to_string(),
        });
    }

    send_files(Arc::clone(&session), files).await?;

    for path_str in &file_paths {
        let file_name = PathBuf::from(path_str)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path_str.clone());
        let _ = app.emit(
            "lan-transfer-event",
            LanTransferEvent {
                event_type: "complete".into(),
                file_name: file_name.clone(),
                message: Some(format!("已发送到 {}", session.display_name)),
            },
        );
    }

    Ok(())
}

/// 发送文本消息到指定设备
#[tauri::command]
pub async fn lan_send_text(
    state: tauri::State<'_, LanTransferState>,
    target_fingerprint: String,
    text: String,
) -> Result<(), String> {
    let shared = Arc::clone(&state.shared);
    let session = shared
        .peers
        .lock()
        .unwrap()
        .get(&target_fingerprint)
        .cloned()
        .ok_or_else(|| "未找到设备（信令未连接或对方不在线）".to_string())?;

    send_text(session, &text).await
}

/// 回应用户对入站传输请求的决定（前端确认 UI → 本命令 → DataChannel 回执）。
///
/// 只在 `request_id` 与当前待确认请求一致时生效：超时自动拒绝 / 被新请求顶掉之后
/// 迟到的点击不会误发给另一个会话。
#[tauri::command]
pub fn lan_respond_request(
    state: tauri::State<'_, LanTransferState>,
    request_id: u64,
    accepted: bool,
) -> Result<(), String> {
    let shared = Arc::clone(&state.shared);
    let pending = shared.pending_incoming.lock().unwrap().take();
    let Some(pending) = pending else {
        return Err("没有待确认的传输请求".to_string());
    };
    if pending.request_id != request_id {
        // 不是当前请求的回执：放回去，让真正匹配的那次点击生效
        *shared.pending_incoming.lock().unwrap() = Some(pending);
        return Err("传输请求已失效（超时或已被新请求取代）".to_string());
    }

    let _ = shared
        .app
        .emit("lan-transfer-request", Option::<LanIncomingRequest>::None);
    crate::plog!(
        "[LAN] 接收确认请求 #{} 用户选择: {}",
        request_id,
        if accepted { "接受" } else { "拒绝" }
    );

    // 回执要走 DataChannel，命令是同步的：丢给异步运行时
    tauri::async_runtime::spawn(async move {
        let Some(dc) = pending.session.dc.lock().await.clone() else {
            crate::plog!("[LAN] 会话已断开，无法回执请求 #{}", request_id);
            return;
        };
        let _ = send_json(
            &dc,
            &json!({"type": "files-transfer-response", "accepted": accepted}),
        )
        .await;
    });
    Ok(())
}

/// 设置接收文件保存目录（持久化到 state.json）
#[tauri::command]
pub fn lan_set_save_dir(
    state: tauri::State<'_, LanTransferState>,
    app: AppHandle,
    path: String,
) -> Result<String, String> {
    let p = PathBuf::from(&path);
    std::fs::create_dir_all(&p).map_err(|e| format!("创建目录失败: {e}"))?;
    let abs = p.canonicalize().map_err(|e| format!("解析路径失败: {e}"))?;
    *state.shared.save_dir.lock().unwrap() = abs.clone();
    if let Some(home) = app.try_state::<crate::pang_pet_home::PangPetHome>() {
        let _ = home.set_lan_setting(
            "lan_save_dir",
            serde_json::json!(abs.to_string_lossy().to_string()),
        );
    }
    Ok(abs.to_string_lossy().to_string())
}

/// 设置信令服务器地址（ws:// 或 wss://；重启连接后生效，持久化到 state.json）
#[tauri::command]
pub fn lan_set_signaling_server(
    state: tauri::State<'_, LanTransferState>,
    app: AppHandle,
    addr: String,
) -> Result<(), String> {
    if !(addr.starts_with("ws://") || addr.starts_with("wss://")) {
        return Err("信令地址需以 ws:// 或 wss:// 开头".to_string());
    }
    *state.shared.signaling_addr.lock().unwrap() = addr.clone();
    if let Some(home) = app.try_state::<crate::pang_pet_home::PangPetHome>() {
        let _ = home.set_lan_setting("lan_signaling_addr", serde_json::json!(addr));
    }
    Ok(())
}

/// 设置自动接受文件开关（持久化到 state.json；开启后收到请求直接落盘）
#[tauri::command]
pub fn lan_set_auto_accept(
    state: tauri::State<'_, LanTransferState>,
    app: AppHandle,
    flag: bool,
) -> Result<(), String> {
    *state.shared.auto_accept.lock().unwrap() = flag;
    if let Some(home) = app.try_state::<crate::pang_pet_home::PangPetHome>() {
        let _ = home.set_lan_setting("lan_auto_accept", serde_json::json!(flag));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        arm_and_send, finish_file_receive, sanitize_filename, signaling_ws_url, unique_path,
        FileMeta, FileReceiveState, LanIncomingRequest,
    };
    use std::fs;
    use std::io::Write;
    use tokio::sync::oneshot;
    use tokio::sync::Mutex as AsyncMutex;

    #[test]
    fn incoming_request_serializes_to_camel_case() {
        // 事件 payload 的字段名必须与 rpc.ts 的 LanIncomingRequest 一致
        let payload = LanIncomingRequest {
            request_id: 7,
            peer_id: "peer-1".into(),
            peer_name: "小明".into(),
            total_size: 2048,
            files: vec![FileMeta {
                name: "报告.pdf".into(),
                mime: "application/pdf".into(),
                size: 2048,
            }],
        };
        let v = serde_json::to_value(&payload).expect("序列化应成功");
        assert_eq!(v["requestId"], 7);
        assert_eq!(v["peerId"], "peer-1");
        assert_eq!(v["peerName"], "小明");
        assert_eq!(v["totalSize"], 2048);
        assert_eq!(v["files"][0]["name"], "报告.pdf");
        assert_eq!(v["files"][0]["mime"], "application/pdf");
    }

    #[test]
    fn arm_and_send_arms_slot_before_sending() {
        // 回归：响应通道必须在发送之前就位。对端（同机/LAN）可能"发送还没返回"就回包，
        // 通道装晚了 handle_dc_json 的 take() 会拿到 None，响应被丢弃、只剩 30s 超时。
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("应能创建 runtime");
        rt.block_on(async {
            let slot: AsyncMutex<Option<oneshot::Sender<bool>>> = AsyncMutex::new(None);
            let slot_ref = &slot;

            let rx = arm_and_send(slot_ref, async {
                // 模拟"发送过程中对端响应已到达"：此刻通道必须已经装好
                let tx = slot_ref.lock().await.take();
                assert!(tx.is_some(), "发送时响应通道必须已就位，否则响应会被丢弃");
                if let Some(tx) = tx {
                    let _ = tx.send(true);
                }
                Ok(())
            })
            .await
            .expect("发送应成功");

            assert_eq!(rx.await, Ok(true), "发送前装的通道应能收到响应");
        });
    }

    #[test]
    fn arm_and_send_clears_slot_when_send_fails() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("应能创建 runtime");
        rt.block_on(async {
            let slot: AsyncMutex<Option<oneshot::Sender<()>>> = AsyncMutex::new(None);
            let result = arm_and_send(&slot, async { Err("发送失败".to_string()) }).await;

            assert!(result.is_err(), "发送失败应透传错误");
            assert!(
                slot.lock().await.is_none(),
                "发送失败后不能残留 sender，否则会被下一次响应误取"
            );
        });
    }

    #[test]
    fn signaling_url_appends_query_to_full_endpoint() {
        // 默认地址已含路径，不能再拼一次 /pairdrop/server
        assert_eq!(
            signaling_ws_url("ws://127.0.0.1:5000/pairdrop/server"),
            "ws://127.0.0.1:5000/pairdrop/server?webrtc_supported=true"
        );
        assert_eq!(
            signaling_ws_url("wss://pang.example.com/pairdrop/server"),
            "wss://pang.example.com/pairdrop/server?webrtc_supported=true"
        );
        // 末尾斜杠不应造成双斜杠
        assert_eq!(
            signaling_ws_url("ws://127.0.0.1:5000/pairdrop/server/"),
            "ws://127.0.0.1:5000/pairdrop/server?webrtc_supported=true"
        );
    }

    #[test]
    fn signaling_url_completes_path_when_only_host_given() {
        assert_eq!(
            signaling_ws_url("ws://127.0.0.1:5000"),
            "ws://127.0.0.1:5000/pairdrop/server?webrtc_supported=true"
        );
        assert_eq!(
            signaling_ws_url("ws://127.0.0.1:5000/"),
            "ws://127.0.0.1:5000/pairdrop/server?webrtc_supported=true"
        );
    }

    #[test]
    fn signaling_url_keeps_existing_query() {
        assert_eq!(
            signaling_ws_url("ws://127.0.0.1:5000/pairdrop/server?peer_id=abc"),
            "ws://127.0.0.1:5000/pairdrop/server?peer_id=abc&webrtc_supported=true"
        );
    }

    #[test]
    fn file_receive_state_returns_error_when_temp_file_cannot_be_created() {
        let temp_dir = tempfile::tempdir().expect("应能创建测试临时目录");
        let missing_dir = temp_dir.path().join("missing");

        let result = FileReceiveState::new(&missing_dir, "test.txt".to_string(), 1);

        assert!(result.is_err());
    }

    #[test]
    fn accepts_ordinary_filenames() {
        for name in [
            "报告.pdf",
            "a.tar.gz",
            "my-file_2026.png",
            "CONtroller.txt", // 只是以 CON 开头，不是保留名
            "LPT.txt",        // 保留名比对只取第一段，LPT 不是设备名
        ] {
            assert_eq!(
                sanitize_filename(name).as_deref(),
                Some(name),
                "普通文件名应原样通过: {name}"
            );
        }
    }

    #[test]
    fn rejects_directory_traversal() {
        for name in [
            "../etc/passwd",
            "..",
            "a/../../b.txt",
            "dir\\file.txt",
            "/abs/path.txt",
            "",
        ] {
            assert!(
                sanitize_filename(name).is_none(),
                "目录穿越应被拒绝: {name:?}"
            );
        }
    }

    #[test]
    fn rejects_windows_reserved_names() {
        for name in [
            "CON", "con", "PRN", "AUX", "NUL", "COM1", "LPT9", "NUL.txt", "com1.log",
        ] {
            assert!(
                sanitize_filename(name).is_none(),
                "Windows 保留名应被拒绝: {name:?}"
            );
        }
    }

    #[test]
    fn rejects_control_and_invisible_chars() {
        for name in [
            "a\u{0}b.txt",    // NUL
            "a\nb.txt",       // 换行
            "a\tb.txt",       // 制表
            "a\u{7F}b.txt",   // DEL
            "a\u{200B}b.txt", // 零宽空格
            "a\u{202E}b.txt", // RTL override
            "a\u{FEFF}b.txt", // BOM
        ] {
            assert!(
                sanitize_filename(name).is_none(),
                "控制/不可见字符应被拒绝: {name:?}"
            );
        }
    }

    #[test]
    fn rejects_windows_trailing_dot_and_space() {
        for name in ["a.txt.", "a.txt ", "report."] {
            assert!(
                sanitize_filename(name).is_none(),
                "Windows 会静默裁掉的尾点/尾空格应被拒绝: {name:?}"
            );
        }
    }

    #[test]
    fn unique_path_avoids_overwriting_existing_file() {
        let temp_dir = tempfile::tempdir().expect("应能创建测试临时目录");
        let base = temp_dir.path();

        assert_eq!(unique_path(base, "a.txt"), Some(base.join("a.txt")));

        fs::write(base.join("a.txt"), b"first").unwrap();
        assert_eq!(unique_path(base, "a.txt"), Some(base.join("a-1.txt")));

        fs::write(base.join("a-1.txt"), b"second").unwrap();
        assert_eq!(unique_path(base, "a.txt"), Some(base.join("a-2.txt")));
    }

    #[test]
    fn unique_path_handles_multi_dot_and_no_extension() {
        let temp_dir = tempfile::tempdir().expect("应能创建测试临时目录");
        let base = temp_dir.path();

        fs::write(base.join("a.tar.gz"), b"x").unwrap();
        assert_eq!(
            unique_path(base, "a.tar.gz"),
            Some(base.join("a.tar-1.gz")),
            "多扩展名只拆最后一段"
        );

        fs::write(base.join("README"), b"x").unwrap();
        assert_eq!(
            unique_path(base, "README"),
            Some(base.join("README-1")),
            "无扩展名文件不应把名字整体当扩展名"
        );
    }

    #[test]
    fn received_file_is_renamed_not_overwritten() {
        let temp_dir = tempfile::tempdir().expect("应能创建测试临时目录");
        let base = temp_dir.path();
        fs::write(base.join("photo.png"), b"old").unwrap();

        let mut state = FileReceiveState::new(base, "photo.png".to_string(), 3).unwrap();
        state.writer.write_all(b"new").unwrap();
        let saved = finish_file_receive(&mut state).expect("落盘应成功");

        assert_eq!(saved, base.join("photo-1.png"));
        assert_eq!(
            fs::read(base.join("photo.png")).unwrap(),
            b"old",
            "原文件不能被覆盖"
        );
        assert_eq!(fs::read(base.join("photo-1.png")).unwrap(), b"new");
        assert!(
            !fs::read_dir(base)
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| e.file_name().to_string_lossy().starts_with(".part-")),
            "临时 .part 文件应已被 rename 掉"
        );
    }
}
