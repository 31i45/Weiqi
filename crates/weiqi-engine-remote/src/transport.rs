//! 行式引擎传输：GTP 与 KataGo Analysis 都按行收发。
//!
//! 真实实现用 [`std::process`] 启动子进程，读线程通过有界通道回传，
//! [`LineTransport::read_line`] 用 `recv_timeout` 实现请求超时而不会永久阻塞。

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::Duration;

use weiqi_engine::EngineError;

/// 引擎输出通道容量；GTP / Analysis 的输出都很短，有界通道足够。
const OUTPUT_QUEUE: usize = 64;

/// 按行通信的引擎传输层。
pub trait LineTransport: Send {
    /// 发送一行（自动补换行并刷新）。
    ///
    /// # Errors
    ///
    /// 管道断开或写入失败时返回 [`EngineError::Crash`]。
    fn send_line(&mut self, line: &str) -> Result<(), EngineError>;

    /// 在 `timeout` 内读取一行。
    ///
    /// # Errors
    ///
    /// 超时返回 [`EngineError::Timeout`]；进程退出返回 [`EngineError::Crash`]。
    fn read_line(&mut self, timeout: Duration) -> Result<String, EngineError>;

    /// 终止底层进程；实现必须幂等。
    fn shutdown(&mut self);
}

/// 基于 `std::process` 的子进程传输。
pub struct ChildTransport {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Result<String, String>>,
    _reader: thread::JoinHandle<()>,
}

impl ChildTransport {
    /// 启动子进程；`program` 与 `args` 直接作为 argv 传给系统，不经过 shell。
    ///
    /// # Errors
    ///
    /// 无法启动进程或无法取得标准输入输出时返回 [`EngineError::Spawn`]。
    pub fn spawn(program: &str, args: &[String]) -> Result<Self, EngineError> {
        if program.is_empty() {
            return Err(EngineError::Spawn(String::from("empty command")));
        }
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            // GUI 进程启动控制台程序（KataGo 等）时不允许弹出黑框抢焦点。
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|err| EngineError::Spawn(err.to_string()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| EngineError::Spawn(String::from("stdin unavailable")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| EngineError::Spawn(String::from("stdout unavailable")))?;
        let (sender, lines) = mpsc::sync_channel(OUTPUT_QUEUE);
        let reader = thread::spawn(move || read_loop(stdout, sender));
        Ok(Self {
            child,
            stdin: Some(stdin),
            lines,
            _reader: reader,
        })
    }
}

impl LineTransport for ChildTransport {
    fn send_line(&mut self, line: &str) -> Result<(), EngineError> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(EngineError::Crash);
        };
        writeln!(stdin, "{line}")
            .and_then(|()| stdin.flush())
            .map_err(|_| EngineError::Crash)
    }

    fn read_line(&mut self, timeout: Duration) -> Result<String, EngineError> {
        match self.lines.recv_timeout(timeout) {
            Ok(Ok(line)) => Ok(line),
            Ok(Err(message)) => Err(EngineError::Protocol(message)),
            Err(RecvTimeoutError::Timeout) => Err(EngineError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(EngineError::Crash),
        }
    }

    fn shutdown(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for ChildTransport {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 读线程：逐行回传，读错误也作为一条消息发送后退出。
fn read_loop(stdout: std::process::ChildStdout, sender: SyncSender<Result<String, String>>) {
    let reader = BufReader::new(stdout);
    for line in reader.lines() {
        let failed = line.is_err();
        if sender.send(line.map_err(|err| err.to_string())).is_err() || failed {
            break;
        }
    }
}

/// 传输工厂：子进程崩溃或超时后需要重新拉起。
pub trait TransportFactory: Send {
    /// 具体传输类型。
    type Transport: LineTransport;

    /// 新建一条传输（启动进程）。
    ///
    /// # Errors
    ///
    /// 启动失败时返回 [`EngineError::Spawn`]。
    fn spawn(&mut self) -> Result<Self::Transport, EngineError>;
}

/// 按固定 argv 启动子进程的工厂。
pub struct ChildFactory {
    program: String,
    args: Vec<String>,
}

impl ChildFactory {
    #[must_use]
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
        }
    }

    /// 从完整 argv 构造；至少需要一个元素。
    ///
    /// # Errors
    ///
    /// argv 为空时返回 [`EngineError::Spawn`]。
    pub fn from_command(command: &[String]) -> Result<Self, EngineError> {
        let mut iter = command.iter().cloned();
        let program = iter
            .next()
            .ok_or_else(|| EngineError::Spawn(String::from("empty command")))?;
        Ok(Self::new(program, iter.collect()))
    }
}

impl TransportFactory for ChildFactory {
    type Transport = ChildTransport;

    fn spawn(&mut self) -> Result<Self::Transport, EngineError> {
        ChildTransport::spawn(&self.program, &self.args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_command_is_rejected() {
        assert!(matches!(
            ChildFactory::from_command(&[]),
            Err(EngineError::Spawn(_))
        ));
        assert!(matches!(
            ChildTransport::spawn("", &[]),
            Err(EngineError::Spawn(_))
        ));
    }

    #[test]
    fn missing_program_reports_spawn_error() {
        let result = ChildTransport::spawn("weiqi-definitely-missing-engine", &[]);
        assert!(matches!(result, Err(EngineError::Spawn(_))));
    }
}
