//! Linux の Minecraft Java 版を、Discord に公式の「Minecraft」として表示させる。
//!
//! Discord のローカル IPC ソケットだけを使う(外部通信・ログイン情報は不使用)。

use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::{fs::MetadataExt, net::UnixStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, thread};

/// Discord 公式検出リストの "Minecraft"
const APP_ID: &str = "1402418491272986635";
const MAIN_CLASSES: [&[u8]; 3] = [
    b"net.minecraft.client.main.Main",                 // バニラ
    b"net.fabricmc.loader.impl.launch.knot.KnotClient", // Fabric
    b"org.quiltmc.loader.impl.launch.knot.KnotClient",  // Quilt
];
const INTERVAL: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FRAME: usize = 1 << 20;
/// /proc の時刻の単位。Linux では 1 秒 = 100 で固定。
const TICKS_PER_SEC: f64 = 100.0;

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

#[derive(Clone, Copy)]
struct Game {
    pid: u32,
    start_ms: u128,
}

fn is_minecraft(cmdline: &[u8]) -> bool {
    let mut args = cmdline.split(|&b| b == 0);
    let exe = args.next().unwrap_or_default();
    let name = exe.rsplit(|&b| b == b'/').next().unwrap_or_default();
    name.starts_with(b"java") && args.any(|a| MAIN_CLASSES.contains(&a))
}

fn start_time_ms(pid: u32) -> Option<u128> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let ticks: f64 = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
    let uptime = fs::read_to_string("/proc/uptime").ok()?;
    let uptime: f64 = uptime.split_whitespace().next()?.parse().ok()?;
    let age = Duration::try_from_secs_f64((uptime - ticks / TICKS_PER_SEC).max(0.0)).ok()?;
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.saturating_sub(age).as_millis())
}

/// その pid がまだ Minecraft か。終了後に番号が再利用された場合も false になる。
fn is_running(pid: u32) -> bool {
    fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| is_minecraft(&c))
}

/// 自分が起動した Minecraft を、全プロセスから探す。
fn find_game(uid: u32) -> Option<Game> {
    fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
        if entry.metadata().ok()?.uid() != uid {
            return None;
        }
        if !is_minecraft(&fs::read(entry.path().join("cmdline")).ok()?) {
            return None;
        }
        Some(Game { pid, start_ms: start_time_ms(pid)? })
    })
}

struct Discord {
    stream: UnixStream,
    buf: Vec<u8>,
}

impl Discord {
    fn connect(uid: u32) -> io::Result<Self> {
        let base = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{uid}"));
        let stream = (0..10)
            .find_map(|i| UnixStream::connect(format!("{base}/discord-ipc-{i}")).ok())
            .ok_or_else(|| io::Error::other("Discord が起動していません"))?;
        let mut discord = Self::new(stream)?;
        discord.send(OP_HANDSHAKE, &format!(r#"{{"v":1,"client_id":"{APP_ID}"}}"#))?;
        discord.wait_for(r#""evt":"READY""#)?;
        Ok(discord)
    }

    fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_write_timeout(Some(REPLY_TIMEOUT))?;
        Ok(Self { stream, buf: Vec::new() })
    }

    fn send(&mut self, op: u32, json: &str) -> io::Result<()> {
        let mut frame = Vec::with_capacity(8 + json.len());
        frame.extend(op.to_le_bytes());
        frame.extend((json.len() as u32).to_le_bytes());
        frame.extend(json.as_bytes());
        self.stream.write_all(&frame)
    }

    /// 受信済みデータから 1 メッセージ分を取り出す。途中までなら None。
    fn take_frame(&mut self) -> io::Result<Option<(u32, String)>> {
        let Some(header) = self.buf.first_chunk::<8>() else {
            return Ok(None);
        };
        let [a, b, c, d, e, f, g, h] = *header;
        let op = u32::from_le_bytes([a, b, c, d]);
        let len = u32::from_le_bytes([e, f, g, h]) as usize;
        if len > MAX_FRAME {
            return Err(io::Error::other("Discord の応答が大きすぎます"));
        }
        if self.buf.len() < 8 + len {
            return Ok(None);
        }
        let body = String::from_utf8_lossy(&self.buf[8..8 + len]).into_owned();
        self.buf.drain(..8 + len);
        Ok(Some((op, body)))
    }

    /// 期限までに届いた 1 メッセージを返す。届かなければ None。
    fn recv(&mut self, deadline: Instant) -> io::Result<Option<String>> {
        loop {
            if let Some((op, body)) = self.take_frame()? {
                match op {
                    OP_CLOSE => {
                        return Err(io::Error::other(format!("Discord が接続を閉じました: {body}")));
                    }
                    OP_PING => self.send(OP_PONG, &body)?,
                    _ => return Ok(Some(body)),
                }
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.stream.set_read_timeout(Some(left))?;
            let mut chunk = [0; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(io::Error::other("Discord との接続が切れました")),
                Ok(n) => self.buf.extend(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn wait_for(&mut self, needle: &str) -> io::Result<String> {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        while let Some(msg) = self.recv(deadline)? {
            if msg.contains(needle) {
                return Ok(msg);
            }
        }
        Err(io::Error::other("Discord から応答がありません"))
    }

    fn set_activity(&mut self, game: Game) -> io::Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let nonce = format!("mdp-{}-{}", std::process::id(), now.as_nanos());
        let Game { pid, start_ms } = game;
        self.send(
            OP_FRAME,
            &format!(
                r#"{{"cmd":"SET_ACTIVITY","nonce":"{nonce}","args":{{"pid":{pid},"activity":{{"type":0,"timestamps":{{"start":{start_ms}}}}}}}}}"#
            ),
        )?;
        let reply = self.wait_for(&nonce)?;
        if reply.contains(r#""evt":"ERROR""#) {
            return Err(io::Error::other(format!("Discord がエラーを返しました: {reply}")));
        }
        Ok(())
    }

    /// 接続を保ったまま待つ。切断されたらエラーになる。
    fn idle(&mut self, time: Duration) -> io::Result<()> {
        let deadline = Instant::now() + time;
        while self.recv(deadline)?.is_some() {}
        Ok(())
    }
}

/// ゲームが終わるまで表示を続ける。戻ると切断され、Discord 側の表示も消える。
fn show(game: Game, uid: u32) -> io::Result<()> {
    let mut discord = Discord::connect(uid)?;
    discord.set_activity(game)?;
    println!("表示開始: Minecraft (pid {})", game.pid);
    // 全プロセスは調べず、表示中のゲームだけを確認する
    while is_running(game.pid) {
        discord.idle(INTERVAL)?;
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let uid = fs::metadata("/proc/self")?.uid();
    let mut last_error = String::new();
    loop {
        if let Some(game) = find_game(uid) {
            match show(game, uid) {
                Ok(()) => {
                    last_error.clear();
                    println!("ゲーム終了: 表示を消しました");
                }
                Err(e) => {
                    // 同じエラーを 5 秒ごとに繰り返し出さない
                    let e = e.to_string();
                    if e != last_error {
                        println!("待機中: {e}");
                        last_error = e;
                    }
                }
            }
        }
        thread::sleep(INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(op: u32, body: &str) -> Vec<u8> {
        [&op.to_le_bytes()[..], &(body.len() as u32).to_le_bytes(), body.as_bytes()].concat()
    }

    #[test]
    fn detects_only_minecraft_java() {
        assert!(is_minecraft(b"/x/bin/java\0-Xmx2G\0net.minecraft.client.main.Main\0--version\0"));
        assert!(is_minecraft(b"java\0net.fabricmc.loader.impl.launch.knot.KnotClient\0"));
        assert!(!is_minecraft(b"/x/bin/java\0-jar\0server.jar\0"));
        assert!(!is_minecraft(b"grep\0net.minecraft.client.main.Main\0"));
        assert!(!is_minecraft(b""));
    }

    #[test]
    fn notices_game_exit() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sh")
            .arg0("java")
            .args(["-c", "echo; read x; :", "net.minecraft.client.main.Main"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // 起動直後はコマンドラインが空に見えるので、動き出すまで待つ
        child.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
        assert!(is_running(child.id()));
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(!is_running(child.id()));
        assert!(!is_running(std::process::id()));
    }

    #[test]
    fn split_frame_survives_timeout() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let mut d = Discord::new(ours).unwrap();
        let data = frame(OP_FRAME, r#"{"evt":"READY"}"#);
        let soon = || Instant::now() + Duration::from_millis(50);
        theirs.write_all(&data[..11]).unwrap();
        assert_eq!(d.recv(soon()).unwrap(), None);
        theirs.write_all(&data[11..]).unwrap();
        assert_eq!(d.recv(soon()).unwrap().unwrap(), r#"{"evt":"READY"}"#);
    }

    #[test]
    fn answers_ping_and_reports_disconnect() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let mut d = Discord::new(ours).unwrap();
        theirs.write_all(&frame(OP_PING, "{}")).unwrap();
        d.idle(Duration::from_millis(50)).unwrap();
        let mut got = [0; 10];
        theirs.read_exact(&mut got).unwrap();
        assert_eq!(got.to_vec(), frame(OP_PONG, "{}"));
        drop(theirs);
        assert!(d.idle(Duration::from_millis(50)).is_err());
    }
}
