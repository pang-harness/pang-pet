//! 桌宠运行日志：写入 `~/.pang-pet/logs/pet-YYYY-MM-DD.log`
//!
//! 对齐服务端 `~/.pang/logs/` 的规范（docs/20260926_2345_日志目录规范.md）：
//! - 日期直接进文件名（按日归档），而不是轮转后缀；
//! - 只保留最近 10 天（含今天），启动时清理过期文件；
//! - 单文件不设大小上限（按天切分已是天然上限）。
//!
//! 用法：把 `eprintln!(..)` 换成 `crate::plog!(..)`，消息会同时输出到
//! stderr（开发调试）与当日日志文件。`init()` 之前（如单元测试、进程最早期）
//! 自动退化为只写 stderr，不会丢日志也不会 panic。

use chrono::Local;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 日志保留天数（含今天），与服务端 /logs/days 默认值一致
pub const RETAIN_DAYS: usize = 10;

/// 日志文件名前缀：pet-YYYY-MM-DD.log
const FILE_PREFIX: &str = "pet-";

/// logs/ 目录；None 表示尚未 init（此时日志只走 stderr）
static LOG_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// 启动时调用一次：建目录、落盘日志路径、清理过期归档
pub fn init(log_dir: &Path) {
    if let Err(e) = fs::create_dir_all(log_dir) {
        eprintln!("[log] 创建日志目录失败 {}: {}", log_dir.display(), e);
        return;
    }
    if let Ok(mut guard) = LOG_DIR.lock() {
        *guard = Some(log_dir.to_path_buf());
    }
    cleanup(log_dir, RETAIN_DAYS);
}

/// 追加一行日志；目录未初始化或写文件失败时静默跳过（不影响 stderr 输出）
pub fn log_line(module: &str, message: &str) {
    let dir = match LOG_DIR.lock() {
        Ok(guard) => match guard.as_ref() {
            Some(d) => d.clone(),
            None => return,
        },
        Err(poisoned) => match poisoned.into_inner().as_ref() {
            Some(d) => d.clone(),
            None => return,
        },
    };
    let now = Local::now();
    let path = dir.join(format!("{}{}.log", FILE_PREFIX, now.format("%Y-%m-%d")));
    // module_path! 带 crate 前缀（tauri_app_lib::xxx），落盘时去掉缩短噪声
    let module = module.strip_prefix("tauri_app_lib::").unwrap_or(module);
    // crate 根本身（lib.rs 顶层）只剩 "tauri_app_lib"，归一化为 "lib"
    let module = if module == "tauri_app_lib" {
        "lib"
    } else {
        module
    };
    let line = format!(
        "[{}] [{}] {}\n",
        now.format("%Y-%m-%d %H:%M:%S%.3f"),
        module,
        message.trim_end()
    );
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// 清理过期日志：删除日期早于 `今天 - (days-1)` 的归档文件
///
/// 只处理 `pet-YYYY-MM-DD.log` 命名的文件，其它文件不受影响。幂等。
pub fn cleanup(log_dir: &Path, days: usize) {
    let cutoff = Local::now().date_naive() - chrono::Duration::days(days.saturating_sub(1) as i64);
    let entries = match fs::read_dir(log_dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(date_str) = name
            .strip_prefix(FILE_PREFIX)
            .and_then(|rest| rest.strip_suffix(".log"))
        else {
            continue;
        };
        let Ok(file_date) = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d") else {
            continue;
        };
        if file_date < cutoff {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 桌宠日志宏：与 `eprintln!` 同参数，同时写 stderr 与 `~/.pang-pet/logs/` 当日文件
#[macro_export]
macro_rules! plog {
    ($($arg:tt)*) => {{
        let __msg = std::format!($($arg)*);
        std::eprintln!("{}", __msg);
        $crate::logging::log_line(::core::module_path!(), &__msg);
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_removes_only_expired_files() {
        let dir = tempfile::tempdir().unwrap();
        let today = Local::now().date_naive();
        let kept = dir.path().join(format!("pet-{}.log", today));
        let boundary = dir.path().join(format!(
            "pet-{}.log",
            today - chrono::Duration::days((RETAIN_DAYS - 1) as i64)
        ));
        let expired = dir
            .path()
            .join(format!("pet-{}.log", today - chrono::Duration::days(30)));
        // 不符合命名规则的文件不能被误删
        let other = dir.path().join("notes.txt");
        for path in [&kept, &boundary, &expired, &other] {
            fs::write(path, "x").unwrap();
        }

        cleanup(dir.path(), RETAIN_DAYS);

        assert!(kept.exists());
        assert!(boundary.exists(), "第 10 天（含今天）应保留");
        assert!(!expired.exists(), "超过保留期应删除");
        assert!(other.exists(), "非日志文件不受影响");
    }

    #[test]
    fn log_line_writes_dated_file_after_init() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path());
        log_line("tauri_app_lib::model_manager", "测试一条日志");
        let path = dir
            .path()
            .join(format!("pet-{}.log", Local::now().date_naive()));
        let content = fs::read_to_string(path).unwrap();
        // crate 前缀被剥掉，消息原样落盘
        assert!(
            content.contains("[model_manager] 测试一条日志"),
            "{content}"
        );
    }
}
