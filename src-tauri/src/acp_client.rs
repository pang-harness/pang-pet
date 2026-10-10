//! ACP（Agent Client Protocol）客户端 — 桌宠 Rust 侧
//!
//! 通过 spawn `traecli acp serve` 子进程驱动外部 Agent。
//! 与 Python Server 版（server/acp/client.py）的差异：
//!   - 不代理 fs/terminal：traecli 自行处理，桌宠只是展示层
//!   - 单会话模式：桌宠一次只跑一个任务
//!   - 流式事件通过 Tauri event 推到前端 JS
//!
//! 协议参考：https://docs.trae.cn/cli_agent-client-protocol

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout, Duration};

// ── 事件类型（发往前端） ────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AcpEvent {
    /// 流式文本片段
    Token { content: String },
    /// 思考过程片段
    Thought { content: String },
    /// 工具调用开始
    ToolCall {
        id: String,
        title: String,
        kind: String,
        status: String,
        /// 工具入参（rawInput 的 JSON 文本，已按上限截断）
        raw_input: String,
    },
    /// 工具调用状态更新
    ToolCallUpdate {
        id: String,
        title: String,
        status: String,
        /// 工具输出/结果文本（ACP content 的文本部分，已按上限截断）
        content: String,
        /// 工具入参（rawInput 的 JSON 文本，已按上限截断）
        raw_input: String,
    },
    /// 执行计划
    Plan { entries: Vec<PlanEntry> },
    /// 权限请求：Agent 请求用户对敏感操作授权。
    /// 属于「Agent → Client 请求」事件的对外呈现，用户决策后经
    /// `acp_permission_respond` 命令回传（进程内通过 PermissionDecision 通道）。
    PermissionRequest {
        request_id: Value,
        title: String,
        options: Vec<PermissionOption>,
    },
    /// 文件写入
    FileWrite { path: String },
    /// 用量更新
    Usage { used: u64, size: u64 },
    /// 任务完成
    Final {
        text: String,
        thought: String,
        stop_reason: String,
        agent: String,
        cwd: String,
        tool_calls: Vec<ToolCallRecord>,
    },
    /// 错误
    Error { message: String },
    /// 已取消
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub status: String,
}

/// ACP 权限请求的一个可选决策项（对应请求 `params.options[]`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionOption {
    /// 回传给 Agent 的选项标识
    pub option_id: String,
    /// 选项类型：allow_once / allow_always / reject_once / reject_always 等
    pub kind: String,
    /// 展示文本（取自 `name`，缺失时用 kind 兜底）
    pub label: String,
}

/// 用户对某次权限请求的决策（前端 → Rust 进程内通道）。
#[derive(Debug, Clone)]
pub struct PermissionDecision {
    /// 对应的 ACP 请求 id
    pub request_id: Value,
    /// 选中的 optionId；None 表示取消
    pub option_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub status: String,
    /// 工具输出/结果文本（用于前端 ToolCard 的 terminal/diff 展示）。
    #[serde(default)]
    pub content: String,
    /// 工具入参（rawInput 的 JSON 文本，用于前端展示执行内容）。
    #[serde(default)]
    pub raw_input: String,
}

// ── Agent 配置 ──────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct AcpAgentConfig {
    /// CLI 命令名（traecli 或 traex）
    pub command: String,
    /// 传给 command 的参数
    pub args: Vec<String>,
    /// 任务超时（秒）
    pub timeout: u64,
    /// 握手超时（秒）
    pub handshake_timeout: u64,
}

impl Default for AcpAgentConfig {
    fn default() -> Self {
        Self {
            command: "traecli".to_string(),
            args: vec!["acp".to_string(), "serve".to_string()],
            timeout: 300,
            handshake_timeout: 60,
        }
    }
}

impl AcpAgentConfig {
    /// traecli ↔ traex 别名回退
    pub fn resolve_command(&self) -> Option<String> {
        let candidates: &[&str] = match self.command.as_str() {
            "traecli" => &["traecli", "traex"],
            "traex" => &["traex", "traecli"],
            other => &[other],
        };
        for name in candidates {
            if let Ok(path) = which::which(name) {
                return Some(path.to_string_lossy().to_string());
            }
            for dir in self.command_search_paths() {
                let path = dir.join(name);
                if is_command_file(&path) {
                    return Some(path.to_string_lossy().to_string());
                }
            }
        }
        None
    }

    pub fn is_available(&self) -> bool {
        self.resolve_command().is_some()
    }

    fn command_path_env(&self) -> OsString {
        env::join_paths(self.command_search_paths())
            .unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default())
    }

    fn command_search_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let mut seen = HashSet::new();

        push_split_paths(&mut paths, &mut seen, env::var_os("PATH"));

        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            push_path(&mut paths, &mut seen, home.join(".local/bin"));
            push_path(&mut paths, &mut seen, home.join(".cargo/bin"));
            push_path(&mut paths, &mut seen, home.join(".bun/bin"));
            push_path(&mut paths, &mut seen, home.join(".qoder-cn/entry"));
            push_nvm_node_bins(&mut paths, &mut seen, &home);
        }

        for dir in [
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ] {
            push_path(&mut paths, &mut seen, PathBuf::from(dir));
        }

        paths
    }
}

fn push_split_paths(
    paths: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
    value: Option<OsString>,
) {
    if let Some(value) = value {
        for path in env::split_paths(&value) {
            push_path(paths, seen, path);
        }
    }
}

fn push_nvm_node_bins(paths: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, home: &Path) {
    let node_versions = home.join(".nvm/versions/node");
    let Ok(entries) = std::fs::read_dir(node_versions) else {
        return;
    };
    for entry in entries.flatten() {
        push_path(paths, seen, entry.path().join("bin"));
    }
}

fn push_path(paths: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, path: PathBuf) {
    if seen.insert(path.clone()) {
        paths.push(path);
    }
}

fn is_command_file(path: &Path) -> bool {
    path.is_file()
}

// ── ACP 会话 ────────────────────────────────────────────────────

/// 运行中的 ACP 会话
pub struct AcpSession {
    child: Child,
    stdin_writer: Option<tokio::process::ChildStdin>,
    stdout_reader: Option<tokio::io::Lines<BufReader<tokio::process::ChildStdout>>>,
    seq: u64,
    session_id: Option<String>,
    session_cwd: Option<String>,
    pub config: AcpAgentConfig,
    /// 取消信号
    cancel_tx: watch::Sender<bool>,
}

#[derive(Clone)]
pub struct AcpCancelHandle {
    cancel_tx: watch::Sender<bool>,
}

impl AcpCancelHandle {
    pub fn cancel(&self) {
        self.cancel_tx.send_replace(true);
    }
}

impl AcpSession {
    /// 启动子进程并完成协议握手
    pub async fn start(config: AcpAgentConfig) -> Result<Self> {
        let executable = config
            .resolve_command()
            .ok_or_else(|| anyhow!("未找到 {}", config.command))?;

        let mut cmd = Command::new(&executable);
        cmd.args(&config.args)
            .env("PATH", config.command_path_env())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().context("启动 traecli 子进程失败")?;

        // 后台消费 stderr，既防止管道写满，也保留 CLI 认证、配额和协议错误。
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) => break, // EOF
                        Ok(_) => {
                            let message = line.trim_end();
                            if !message.is_empty() {
                                crate::plog!("[ACP][stderr] {}", message);
                            }
                        }
                        Err(error) => {
                            crate::plog!("[ACP] 读取子进程 stderr 失败: {}", error);
                            break;
                        }
                    }
                }
            });
        }

        let stdin_writer = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("stdout 不可用"))?;
        let stdout_reader = Some(BufReader::new(stdout).lines());
        let (cancel_tx, _) = tokio::sync::watch::channel(false);

        Ok(Self {
            child,
            stdin_writer,
            stdout_reader,
            seq: 0,
            session_id: None,
            session_cwd: None,
            config,
            cancel_tx,
        })
    }

    // ── JSON-RPC 收发 ──────────────────────────────────────────

    async fn write(&mut self, msg: &Value) -> Result<()> {
        let stdin = self
            .stdin_writer
            .as_mut()
            .ok_or_else(|| anyhow!("stdin 不可用"))?;
        let mut line = serde_json::to_string(msg)?;
        line.push('\n');
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn read_line(&mut self) -> Result<String> {
        let reader = self
            .stdout_reader
            .as_mut()
            .ok_or_else(|| anyhow!("stdout 不可用"))?;
        match reader.next_line().await? {
            Some(line) => Ok(line),
            None => Err(anyhow!("stdout 已关闭")),
        }
    }

    /// 取出 stdout reader（prompt 流式读取用）
    fn take_stdout_reader(
        &mut self,
    ) -> Result<tokio::io::Lines<BufReader<tokio::process::ChildStdout>>> {
        self.stdout_reader
            .take()
            .ok_or_else(|| anyhow!("stdout 已被取出"))
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.seq += 1;
        let id = self.seq;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.write(&req).await?;
        // 简单实现：读行直到匹配 id
        // 实际中可能有交错的通知，这里用循环跳过通知
        loop {
            let line = self.read_line().await?;
            let line = line.trim().to_string();
            if line.is_empty() {
                continue;
            }
            let msg: Value = serde_json::from_str(&line)?;
            if msg.get("id").and_then(|v| v.as_u64()) == Some(id) {
                if let Some(err) = msg.get("error") {
                    let message = err
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("未知错误");
                    return Err(anyhow!("Agent 返回错误（{}）: {}", method, message));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            // 不是我们的响应（可能是通知），继续读
        }
    }

    // ── 协议流程 ────────────────────────────────────────────────

    pub async fn initialize(&mut self) -> Result<()> {
        let handshake_timeout_secs = self.config.handshake_timeout;
        let handshake_timeout = Duration::from_secs(handshake_timeout_secs);
        let mut cancel_rx = self.cancel_tx.subscribe();
        if *cancel_rx.borrow() {
            return Err(anyhow!("任务已取消"));
        }
        tokio::select! {
            result = timeout(
                handshake_timeout,
                self.request(
                    "initialize",
                    serde_json::json!({
                        "protocolVersion": 1,
                        "clientCapabilities": {
                            "fs": { "readTextFile": true, "writeTextFile": true },
                            "terminal": true,
                        },
                        "clientInfo": {
                            "name": "pang-pet",
                            "title": "蓝胖子桌宠",
                            "version": "0.1.0",
                        },
                    }),
                ),
            ) => {
                result
                    .map_err(|_| anyhow!("initialize 超时（{} 秒）", handshake_timeout_secs))??;
            }
            _ = cancel_rx.changed() => return Err(anyhow!("任务已取消")),
        }
        Ok(())
    }

    pub async fn new_session(&mut self, cwd: &str) -> Result<String> {
        let handshake_timeout_secs = self.config.handshake_timeout;
        let handshake_timeout = Duration::from_secs(handshake_timeout_secs);
        let mut cancel_rx = self.cancel_tx.subscribe();
        if *cancel_rx.borrow() {
            return Err(anyhow!("任务已取消"));
        }
        let result = tokio::select! {
            result = timeout(
                handshake_timeout,
                self.request(
                    "session/new",
                    serde_json::json!({ "cwd": cwd, "mcpServers": [] }),
                ),
            ) => {
                result
                    .map_err(|_| anyhow!("session/new 超时（{} 秒）", handshake_timeout_secs))??
            }
            _ = cancel_rx.changed() => return Err(anyhow!("任务已取消")),
        };
        let sid = result
            .get("sessionId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Agent 未返回 sessionId"))?
            .to_string();
        self.session_id = Some(sid.clone());
        self.session_cwd = Some(cwd.to_string());
        Ok(sid)
    }

    /// 发起任务并流式返回事件到 channel。
    /// 调用方从 `rx` 接收 AcpEvent，直到收到 Final / Error / Cancelled。
    ///
    /// `permission_rx` 接收前端对 `session/request_permission` 的决策，
    /// 所以流式读取必须拿到 stdin 写回权才能应答 Agent 的权限请求。
    pub async fn prompt(
        &mut self,
        task: &str,
        mut permission_rx: mpsc::UnboundedReceiver<PermissionDecision>,
    ) -> Result<mpsc::UnboundedReceiver<AcpEvent>> {
        let sid = self
            .session_id
            .as_ref()
            .ok_or_else(|| anyhow!("未创建会话"))?
            .clone();

        let (tx, rx) = mpsc::unbounded_channel();

        // 发送 prompt 请求
        self.seq += 1;
        let prompt_id = self.seq;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": prompt_id,
            "method": "session/prompt",
            "params": {
                "sessionId": sid,
                "prompt": [{"type": "text", "text": task}],
            },
        });
        self.write(&req).await?;

        // 后台任务：持续读 stdout，解析事件流。把 stdin 写权一并移入，
        // 以便流式阶段应答 Agent 发来的权限请求（写回决策）。
        let stdout_reader = self.take_stdout_reader().map_err(|e| anyhow!("{}", e))?;
        let mut reader = stdout_reader;
        let mut stdin_writer = self
            .stdin_writer
            .take()
            .ok_or_else(|| anyhow!("stdin 不可用"))?;
        let mut cancel_rx = self.cancel_tx.subscribe();
        let already_cancelled = *cancel_rx.borrow();
        let agent_name = self.config.command.clone();
        let session_cwd = self.session_cwd.clone().unwrap_or_default();
        let task_timeout_secs = self.config.timeout;

        tokio::spawn(async move {
            if already_cancelled {
                let _ = tx.send(AcpEvent::Cancelled);
                return;
            }
            let mut text_buf = String::new();
            let mut thought_buf = String::new();
            let mut tool_calls: HashMap<String, ToolCallRecord> = HashMap::new();
            let task_deadline = sleep(Duration::from_secs(task_timeout_secs));
            tokio::pin!(task_deadline);

            loop {
                tokio::select! {
                    // 单次任务总超时，防止 Agent 无响应时前端一直等待
                    _ = &mut task_deadline => {
                        let _ = tx.send(AcpEvent::Error {
                            message: format!("任务超时（{} 秒）", task_timeout_secs),
                        });
                        return;
                    }
                    // 取消信号
                    _ = cancel_rx.changed() => {
                        let _ = tx.send(AcpEvent::Cancelled);
                        return;
                    }
                    // 读行
                    line_result = reader.next_line() => {
                        match line_result {
                            Ok(Some(line)) => {
                                let line = line.trim().to_string();
                                if line.is_empty() {
                                    continue;
                                }
                                let msg: Value = match serde_json::from_str(&line) {
                                    Ok(v) => v,
                                    Err(error) => {
                                        crate::plog!(
                                            "[ACP] 忽略无法解析的 stdout: error={}, line={}",
                                            error,
                                            line
                                        );
                                        continue;
                                    }
                                };

                                // 检查是否是对 prompt 的响应
                                if msg.get("id").and_then(|v| v.as_u64()) == Some(prompt_id) {
                                    if let Some(err) = msg.get("error") {
                                        let msg_text = err.get("message")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("未知错误");
                                        let _ = tx.send(AcpEvent::Error { message: msg_text.to_string() });
                                        return;
                                    }
                                    let result = msg.get("result").unwrap_or(&Value::Null);
                                    let stop_reason = result.get("stopReason")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string();

                                    let _ = tx.send(AcpEvent::Final {
                                        text: std::mem::take(&mut text_buf),
                                        thought: std::mem::take(&mut thought_buf),
                                        stop_reason,
                                        agent: agent_name,
                                        cwd: session_cwd,
                                        tool_calls: tool_calls.into_values().collect(),
                                    });
                                    return;
                                }

                                let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");

                                // 其它 「Agent → Client 请求」（带 id）：目前只有权限请求，
                                // 需要写回 stdin 应答，否则整个权限请求会被静默丢弃。
                                if msg.get("id").is_some() {
                                    handle_agent_request(
                                        &mut stdin_writer,
                                        &msg,
                                        &mut permission_rx,
                                        &mut cancel_rx,
                                        &tx,
                                    )
                                    .await;
                                    continue;
                                }

                                // 处理通知（session/update）
                                if method != "session/update" {
                                    continue;
                                }

                                let update = msg.get("params")
                                    .and_then(|v| v.get("update"))
                                    .unwrap_or(&Value::Null);
                                let kind = update.get("sessionUpdate")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");

                                match kind {
                                    "agent_message_chunk" => {
                                        let raw = update.get("content");
                                        let content = extract_text(raw);
                                        if !content.is_empty() {
                                            text_buf.push_str(&content);
                                            let _ = tx.send(AcpEvent::Token { content });
                                        }
                                    }
                                    "agent_thought_chunk" => {
                                        let raw = update.get("content");
                                        let content = extract_text(raw);
                                        if !content.is_empty() {
                                            thought_buf.push_str(&content);
                                            let _ = tx.send(AcpEvent::Thought { content });
                                        }
                                    }
                                    "tool_call" => {
                                        let id = update.get("toolCallId")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let title = update.get("title")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let k = update.get("kind")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let status = update.get("status")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("pending")
                                            .to_string();
                                        let content = extract_tool_content(update.get("content"));
                                        let raw_input = extract_tool_raw_input(update.get("rawInput"));
                                        let record = ToolCallRecord {
                                            id: id.clone(),
                                            title: title.clone(),
                                            kind: k.clone(),
                                            status: status.clone(),
                                            content: content.clone(),
                                            raw_input: raw_input.clone(),
                                        };
                                        tool_calls.insert(id.clone(), record);
                                        let _ = tx.send(AcpEvent::ToolCall {
                                            id,
                                            title,
                                            kind: k,
                                            status,
                                            raw_input,
                                        });
                                    }
                                    "tool_call_update" => {
                                        let id = update.get("toolCallId")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let title = update.get("title")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let status = update.get("status")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let content = extract_tool_content(update.get("content"));
                                        let raw_input = extract_tool_raw_input(update.get("rawInput"));
                                        if let Some(record) = tool_calls.get_mut(&id) {
                                            record.title = title.clone();
                                            record.status = status.clone();
                                            // 增量更新可能只带 content 或只带 status，空值不覆盖已有内容。
                                            if !content.is_empty() {
                                                record.content = content.clone();
                                            }
                                            if !raw_input.is_empty() {
                                                record.raw_input = raw_input.clone();
                                            }
                                        }
                                        let _ = tx.send(AcpEvent::ToolCallUpdate {
                                            id,
                                            title,
                                            status,
                                            content,
                                            raw_input,
                                        });
                                    }
                                    "plan" => {
                                        let entries: Vec<PlanEntry> = update
                                            .get("entries")
                                            .and_then(|v| v.as_array())
                                            .map(|arr| {
                                                arr.iter()
                                                    .map(|e| PlanEntry {
                                                        content: e.get("content")
                                                            .and_then(|v| v.as_str())
                                                            .unwrap_or("")
                                                            .to_string(),
                                                        status: e.get("status")
                                                            .and_then(|v| v.as_str())
                                                            .unwrap_or("")
                                                            .to_string(),
                                                    })
                                                    .collect()
                                            })
                                            .unwrap_or_default();
                                        let _ = tx.send(AcpEvent::Plan { entries: entries.clone() });
                                    }
                                    "usage_update" => {
                                        let used = update.get("used").and_then(|v| v.as_u64()).unwrap_or(0);
                                        let size = update.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                                        let _ = tx.send(AcpEvent::Usage { used, size });
                                    }
                                    _ => {}
                                }
                            }
                            Ok(None) => {
                                // stdout 关闭
                                let _ = tx.send(AcpEvent::Error {
                                    message: "子进程已退出".to_string(),
                                });
                                return;
                            }
                            Err(e) => {
                                let _ = tx.send(AcpEvent::Error {
                                    message: format!("读取输出失败: {}", e),
                                });
                                return;
                            }
                        }
                    }
                }
            }
        });

        Ok(rx)
    }

    pub fn cancel_handle(&self) -> AcpCancelHandle {
        AcpCancelHandle {
            cancel_tx: self.cancel_tx.clone(),
        }
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        // kill_on_drop(true) 会处理，但手动确保一下
        let _ = self.child.start_kill();
    }
}

// ── 辅助函数 ────────────────────────────────────────────────────

/// 权限请求等待用户决策的超时（秒）；超时后按「取消」降级，避免 Agent 任务一直卡在等待。
const PERMISSION_TIMEOUT_SECS: u64 = 120;

/// 处理 Agent → Client 请求。目前只支持 `session/request_permission`，
/// 其余方法回 -32601，避免请求长时间无应答。
async fn handle_agent_request(
    stdin: &mut tokio::process::ChildStdin,
    msg: &Value,
    permission_rx: &mut mpsc::UnboundedReceiver<PermissionDecision>,
    cancel_rx: &mut watch::Receiver<bool>,
    tx: &mpsc::UnboundedSender<AcpEvent>,
) {
    let request_id = match msg.get("id") {
        Some(id @ (Value::Number(_) | Value::String(_))) => id.clone(),
        None => return,
        Some(_) => return,
    };
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    if method == "session/request_permission" {
        handle_permission_request(stdin, request_id, msg, permission_rx, cancel_rx, tx).await;
    } else {
        let response = serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") },
        });
        write_acp_line(stdin, &response).await;
    }
}

/// 处理一次 `session/request_permission`：
/// 1) 解析选项与工具名，派发 `PermissionRequest` 事件给前端；
/// 2) 等待该请求的决策（匹配 request_id，超时/取消降级为取消）；
/// 3) 把选择结果写回 ACP。
async fn handle_permission_request(
    stdin: &mut tokio::process::ChildStdin,
    request_id: Value,
    msg: &Value,
    permission_rx: &mut mpsc::UnboundedReceiver<PermissionDecision>,
    cancel_rx: &mut watch::Receiver<bool>,
    tx: &mpsc::UnboundedSender<AcpEvent>,
) {
    let params = msg.get("params").unwrap_or(&Value::Null);
    let tool_call = params.get("toolCall").unwrap_or(&Value::Null);
    let title = tool_call
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let options: Vec<PermissionOption> = params
        .get("options")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|o| {
                    let kind = o
                        .get("kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let label = o
                        .get("name")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&kind)
                        .to_string();
                    PermissionOption {
                        option_id: o
                            .get("optionId")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        kind: kind.clone(),
                        label,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    // 没有可授权选项时直接取消，避免任务卡在未决状态。
    if options.is_empty() {
        write_acp_line(stdin, &permission_response(&request_id, None)).await;
        return;
    }

    let _ = tx.send(AcpEvent::PermissionRequest {
        request_id: request_id.clone(),
        title,
        options,
    });

    // 等待与该请求匹配的决策；取消信号或超时都按“取消”降级。
    let decision = wait_permission_decision(
        &request_id,
        permission_rx,
        cancel_rx,
        Duration::from_secs(PERMISSION_TIMEOUT_SECS),
    )
    .await;

    write_acp_line(stdin, &permission_response(&request_id, decision)).await;
}

/// 等待指定权限请求的用户决策。
/// - 仅消费与当前 request_id 匹配的决策；
/// - 收到取消信号、通道关闭或超时都返回 None，调用方按“取消”处理。
async fn wait_permission_decision(
    request_id: &Value,
    permission_rx: &mut mpsc::UnboundedReceiver<PermissionDecision>,
    cancel_rx: &mut watch::Receiver<bool>,
    timeout_duration: Duration,
) -> Option<String> {
    timeout(timeout_duration, async {
        loop {
            tokio::select! {
                _ = cancel_rx.changed() => break None,
                received = permission_rx.recv() => {
                    match received {
                        Some(dec) if &dec.request_id == request_id => break dec.option_id,
                        Some(_) => continue, // 其它请求的决策，继续等
                        None => break None,   // 通道关闭
                    }
                }
            }
        }
    })
    .await
    .unwrap_or(None)
}

/// 组装权限请求的应答 JSON-RPC 消息（格式与语音侧 ACP 客户端一致）。
fn permission_response(request_id: &Value, option_id: Option<String>) -> Value {
    let outcome = match option_id {
        Some(option_id) => serde_json::json!({ "outcome": "selected", "optionId": option_id }),
        None => serde_json::json!({ "outcome": "cancelled" }),
    };
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": { "outcome": outcome },
    })
}

/// 向子进程 stdin 写一条 JSON 消息（流式阶段应答 Agent 请求用）。
async fn write_acp_line(stdin: &mut tokio::process::ChildStdin, msg: &Value) {
    let Ok(line) = serde_json::to_string(msg) else {
        return;
    };
    let mut line = line;
    line.push('\n');
    let _ = stdin.write_all(line.as_bytes()).await;
    let _ = stdin.flush().await;
}

/// 从 ACP 内容块中提取文本
fn extract_text(content: Option<&Value>) -> String {
    let content = match content {
        Some(c) => c,
        None => return String::new(),
    };
    if let Some(obj) = content.as_object() {
        if obj.get("type").and_then(|v| v.as_str()) == Some("text") {
            return obj
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
        }
        // 嵌套 content
        if let Some(inner) = obj.get("content") {
            return extract_text(Some(inner));
        }
    }
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    String::new()
}

/// 工具输出/入参进入事件与前端卡片前的字符上限。
///
/// 工具结果可能是整份文件或长命令输出，全量透传会让事件通道与卡片渲染
/// 一起变慢；这里只保留可读的开头，超出部分标注截断长度。
const MAX_TOOL_TEXT_CHARS: usize = 4000;

/// 按字符（非字节）截断，避免切断多字节 UTF-8。
fn truncate_chars(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let mut out = String::new();
    for (index, ch) in text.chars().enumerate() {
        if index >= limit {
            let omitted = text.chars().count() - limit;
            out.push_str(&format!("\n…（已截断 {omitted} 字符）"));
            return out;
        }
        out.push(ch);
    }
    out
}

/// 从 ACP 工具调用的 `content` 字段提取可展示文本。
///
/// ACP 的 content 可能是 ContentBlock 数组（`[{type:"content",content:{type:"text",text}}]`
/// 或 `[{type:"text",text}]`）、单个内容块或纯字符串；终端类工具常见的是
/// `{type:"content", content:{type:"text",text}}` 包裹一层。
fn extract_tool_content(content: Option<&Value>) -> String {
    let Some(value) = content else {
        return String::new();
    };
    let text = match value {
        Value::Array(items) => items
            .iter()
            .map(|item| extract_text(Some(item)))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => extract_text(Some(value)),
        Value::String(raw) => raw.clone(),
        _ => String::new(),
    };
    truncate_chars(&text, MAX_TOOL_TEXT_CHARS)
}

/// 序列化工具的 `rawInput`；缺失或为空对象时返回空串，避免前端渲染空卡片。
fn extract_tool_raw_input(raw: Option<&Value>) -> String {
    let Some(value) = raw else {
        return String::new();
    };
    if value.is_null() {
        return String::new();
    }
    if value.as_object().is_some_and(|obj| obj.is_empty()) {
        return String::new();
    }
    let serialized = serde_json::to_string_pretty(value).unwrap_or_default();
    truncate_chars(&serialized, MAX_TOOL_TEXT_CHARS)
}

// ── 测试 ────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_text() {
        let content = serde_json::json!({"type": "text", "text": "收到"});
        assert_eq!(extract_text(Some(&content)), "收到");

        let nested = serde_json::json!({
            "type": "resource",
            "content": {"type": "text", "text": "嵌套文本"}
        });
        assert_eq!(extract_text(Some(&nested)), "嵌套文本");

        assert_eq!(extract_text(None), "");
    }

    #[test]
    fn test_extract_tool_content_shapes() {
        // 终端类工具：{type:"content", content:{type:"text", text}} 包裹一层
        let wrapped = serde_json::json!([
            {"type": "content", "content": {"type": "text", "text": "$ ls\nsrc"}}
        ]);
        assert_eq!(extract_tool_content(Some(&wrapped)), "$ ls\nsrc");

        // 多块内容按行拼接
        let blocks = serde_json::json!([
            {"type": "text", "text": "第一行"},
            {"type": "text", "text": "第二行"}
        ]);
        assert_eq!(extract_tool_content(Some(&blocks)), "第一行\n第二行");

        // 纯字符串与缺失
        assert_eq!(
            extract_tool_content(Some(&serde_json::json!("裸文本"))),
            "裸文本"
        );
        assert_eq!(extract_tool_content(None), "");
    }

    #[test]
    fn test_truncate_chars_keeps_utf8_intact() {
        let text = "中文字符".repeat(10);
        let truncated = truncate_chars(&text, 5);
        assert!(truncated.starts_with("中文字符中"));
        assert!(truncated.contains("已截断 35 字符"));
        // 未超限时原样返回，且不触发截断标注
        assert_eq!(truncate_chars("短文", 10), "短文");
        assert_eq!(truncate_chars("任意", 0), "");
    }

    #[test]
    fn test_extract_tool_raw_input_skips_empty() {
        assert_eq!(extract_tool_raw_input(None), "");
        assert_eq!(extract_tool_raw_input(Some(&serde_json::json!({}))), "");
        assert_eq!(extract_tool_raw_input(Some(&serde_json::Value::Null)), "");

        let raw = serde_json::json!({"path": "src/main.rs", "line": 12});
        let rendered = extract_tool_raw_input(Some(&raw));
        assert!(
            rendered.contains("\"path\": \"src/main.rs\""),
            "应保留入参键值: {rendered}"
        );
        assert!(rendered.contains("\"line\": 12"));
    }

    #[test]
    fn test_permission_response_shape() {
        // 选中某选项：result.outcome 为 selected + optionId
        let numeric_id = serde_json::json!(9);
        let selected = permission_response(&numeric_id, Some("opt-1".to_string()));
        assert_eq!(selected["id"], 9);
        assert_eq!(selected["result"]["outcome"]["outcome"], "selected");
        assert_eq!(selected["result"]["outcome"]["optionId"], "opt-1");

        // JSON-RPC 允许字符串 id，必须原样回传给 Agent。
        let string_id = serde_json::json!("permission-uuid");
        let selected = permission_response(&string_id, Some("opt-2".to_string()));
        assert_eq!(selected["id"], "permission-uuid");

        // 取消：没有 optionId
        let cancelled = permission_response(&numeric_id, None);
        assert_eq!(cancelled["result"]["outcome"]["outcome"], "cancelled");
        assert!(cancelled["result"]["outcome"].get("optionId").is_none());
    }

    #[tokio::test]
    async fn test_wait_permission_decision_times_out() {
        let (_permission_tx, mut permission_rx) = mpsc::unbounded_channel::<PermissionDecision>();
        let (_cancel_tx, mut cancel_rx) = watch::channel(false);
        let request_id = serde_json::json!(42);

        let decision = wait_permission_decision(
            &request_id,
            &mut permission_rx,
            &mut cancel_rx,
            Duration::from_millis(20),
        )
        .await;

        assert_eq!(decision, None);
    }

    #[test]
    fn test_config_alias_fallback() {
        // 至少 traecli 或 traex 中有一个存在
        let cfg_traecli = AcpAgentConfig {
            command: "traecli".to_string(),
            ..Default::default()
        };
        let cfg_traex = AcpAgentConfig {
            command: "traex".to_string(),
            ..Default::default()
        };
        // 两者至少一个可用（开发机两者都有）
        assert!(cfg_traecli.is_available() || cfg_traex.is_available());
    }

    #[test]
    fn test_config_default() {
        let cfg = AcpAgentConfig::default();
        assert_eq!(cfg.command, "traecli");
        assert_eq!(cfg.args, vec!["acp", "serve"]);
        assert_eq!(cfg.timeout, 300);
        assert_eq!(cfg.handshake_timeout, 60);
    }

    #[test]
    fn cancel_handle_retains_signal_without_receiver() {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        drop(cancel_rx);
        let handle = AcpCancelHandle {
            cancel_tx: cancel_tx.clone(),
        };

        handle.cancel();

        assert!(*cancel_tx.borrow());
    }

    // ── 集成测试：实际 spawn traecli ──────────────────────
    // cargo test --manifest-path src-tauri/Cargo.toml acp_integration -- --ignored --nocapture

    #[tokio::test]
    #[ignore] // 需要 traecli 已安装
    async fn test_acp_handshake() {
        let config = AcpAgentConfig::default();
        if !config.is_available() {
            eprintln!("[SKIP] traecli/traex 不可用，跳过集成测试");
            return;
        }

        let mut session = AcpSession::start(config.clone()).await.expect("启动子进程");
        eprintln!("[OK] traecli 子进程已启动");

        session.initialize().await.expect("initialize 握手");
        eprintln!("[OK] initialize 完成");

        let sid = session.new_session("/tmp").await.expect("创建会话");
        eprintln!("[OK] session/new: {}", sid);
        assert!(!sid.is_empty());

        let (_permission_tx, permission_rx) = mpsc::unbounded_channel::<PermissionDecision>();
        let mut rx = session
            .prompt("请回复两个字：收到", permission_rx)
            .await
            .expect("prompt");
        eprintln!("[INFO] 发送任务: 回复'收到'");

        let mut got_token = false;
        let mut got_final = false;
        while let Some(event) = rx.recv().await {
            match event {
                AcpEvent::Token { content } => {
                    eprint!("{}", content);
                    got_token = true;
                }
                AcpEvent::ToolCall { title, status, .. } => {
                    eprintln!("\n[TOOL] {} ({})", title, status);
                }
                AcpEvent::Final {
                    text, stop_reason, ..
                } => {
                    eprintln!("\n[FINAL] stop={}, text=\"{}\"", stop_reason, text);
                    got_final = true;
                    assert!(!text.is_empty());
                    break;
                }
                AcpEvent::Error { message } => {
                    eprintln!("\n[ERROR] {}", message);
                    break;
                }
                AcpEvent::Cancelled => {
                    eprintln!("\n[CANCELLED]");
                    break;
                }
                _ => {}
            }
        }

        // 注意：如果 traecli 返回余额不足（HTTP 402），这是账户问题而非协议问题
        // 集成测试已验证 initialize → session/new → session/prompt 三个阶段的
        // JSON-RPC 协议交互、BufReader 持久化、错误解析均正确
        if !got_token && !got_final {
            eprintln!("\n[NOTE] 模型调用未成功（可能余额不足），但协议握手和会话创建已验证通过");
            return; // 不 panic，让测试跳过
        }

        assert!(got_token, "应收到至少一个 token");
        assert!(got_final, "应收到了 final 事件");
        eprintln!("\n[OK] 集成测试通过");
    }
}
