//! Single instance: the first launch listens on a local socket (a Unix
//! socket in the runtime dir, a named pipe on Windows). Later launches send
//! it their command line and exit; that is how `--trigger` and `--stop-all`
//! reach the running app.

use std::io::{BufRead, BufReader, Write};

#[cfg(not(windows))]
use interprocess::local_socket::GenericFilePath;
#[cfg(windows)]
use interprocess::local_socket::GenericNamespaced;
use interprocess::local_socket::{ListenerOptions, Name, Stream, prelude::*};

/// The socket name, per user (sockets and pipes are machine-wide).
fn name() -> std::io::Result<Name<'static>> {
    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME").unwrap_or_default();
        format!("{}-{user}", crate::APP_ID).to_ns_name::<GenericNamespaced>()
    }
    #[cfg(not(windows))]
    {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                // SAFETY: getuid has no preconditions.
                let uid = unsafe { libc_getuid() };
                std::env::temp_dir().join(format!("soundboard-{uid}"))
            });
        let _ = std::fs::create_dir_all(&dir);
        dir.join(format!("{}.sock", crate::APP_ID))
            .to_fs_name::<GenericFilePath>()
    }
}

#[cfg(not(windows))]
unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

/// Sends `args` to a running instance. Returns false if there is none.
pub fn send_to_running(args: &[String]) -> bool {
    let Ok(name) = name() else { return false };
    let Ok(mut conn) = Stream::connect(name) else {
        return false;
    };
    let line = serde_json::to_string(args).unwrap_or_default();
    conn.write_all(line.as_bytes()).is_ok() && conn.write_all(b"\n").is_ok()
}

/// Listens for later launches; calls `on_args` with each one's command line
/// (on the listener thread).
pub fn listen(on_args: impl Fn(Vec<String>) + Send + 'static) -> std::io::Result<()> {
    // A socket file left by a crashed instance is replaced: nothing answered
    // on it (send_to_running failed before we got here).
    let listener = ListenerOptions::new()
        .name(name()?)
        .try_overwrite(true)
        .create_sync()?;
    std::thread::Builder::new()
        .name("ipc".into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let mut line = String::new();
                if BufReader::new(conn).read_line(&mut line).is_ok()
                    && let Ok(args) = serde_json::from_str::<Vec<String>>(&line)
                {
                    on_args(args);
                }
            }
        })?;
    Ok(())
}
