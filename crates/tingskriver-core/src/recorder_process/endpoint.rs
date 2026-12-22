//! The local channel, reachable by the current user only: a named pipe with
//! an access list for this account's SID on Windows, a socket in a folder with
//! mode 0700 elsewhere. Every recorder has its own name, found through
//! [`super::Active`].

use std::io;
use std::path::Path;

use tokio::io::{AsyncRead, AsyncWrite};

/// A connection, whatever the platform.
pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}
pub type Stream = Box<dyn Duplex>;

pub use platform::{connect, name, Listener};

#[cfg(windows)]
mod platform {
    use super::*;
    use crate::single_instance::windows_identity;
    use std::time::Duration;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer};

    const ERROR_PIPE_BUSY: i32 = 231;

    pub fn name(_state_dir: &Path, instance: &str) -> String {
        format!(r"\\.\pipe\{}.recorder-{instance}", crate::paths::APP_ID)
    }

    pub struct Listener {
        name: String,
        next: NamedPipeServer,
    }

    impl Listener {
        pub fn bind(name: &str) -> io::Result<Listener> {
            Ok(Listener {
                name: name.to_string(),
                next: windows_identity::server(name, true)?,
            })
        }

        pub async fn accept(&mut self) -> io::Result<Stream> {
            self.next.connect().await?;
            let next = windows_identity::server(&self.name, false)?;
            Ok(Box::new(std::mem::replace(&mut self.next, next)))
        }
    }

    pub async fn connect(name: &str) -> io::Result<Stream> {
        let mut attempts = 0;
        let client = loop {
            match ClientOptions::new().open(name) {
                Ok(client) => break client,
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < 40 => {
                    attempts += 1;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => return Err(e),
            }
        };
        windows_identity::verify_server(&client)
            .map_err(|_| io::Error::other("the recorder's pipe belongs to another account"))?;
        Ok(Box::new(client))
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::{UnixListener, UnixStream};

    pub fn name(state_dir: &Path, instance: &str) -> String {
        state_dir
            .join(format!("{instance}.sock"))
            .to_string_lossy()
            .into_owned()
    }

    pub struct Listener {
        path: std::path::PathBuf,
        listener: UnixListener,
    }

    impl Listener {
        /// The folder must already be private (`create_state_dir`).
        #[allow(clippy::disallowed_methods)] // Once, before the recording.
        pub fn bind(name: &str) -> io::Result<Listener> {
            let listener = UnixListener::bind(name)?;
            std::fs::set_permissions(name, std::fs::Permissions::from_mode(0o600))?;
            Ok(Listener {
                path: name.into(),
                listener,
            })
        }

        pub async fn accept(&mut self) -> io::Result<Stream> {
            Ok(Box::new(self.listener.accept().await?.0))
        }
    }

    impl Drop for Listener {
        #[allow(clippy::disallowed_methods)] // The recorder's own socket.
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub async fn connect(name: &str) -> io::Result<Stream> {
        Ok(Box::new(UnixStream::connect(name).await?))
    }
}
