//! A private Unix socket with a peer check in both directions.
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tokio::net::{UnixListener, UnixStream};

const SOCKET: &str = "restricted.sock";

fn check_owner(uid: u32) -> io::Result<()> {
    if uid != rustix::process::geteuid().as_raw() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

pub(super) fn check_home(home: &Path) -> io::Result<()> {
    let info = home.symlink_metadata()?;
    check_owner(info.uid())?;
    if !info.is_dir() || info.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "expected an owner-only directory",
        ));
    }
    Ok(())
}

pub(super) struct Listener {
    socket: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
}

impl Listener {
    /// Only the holder of the profile lock may retire a stale socket.
    pub(super) fn bind(home: &Path) -> io::Result<Self> {
        let path = home.join(SOCKET);
        match path.symlink_metadata() {
            Ok(info) if info.file_type().is_socket() => {
                check_owner(info.uid())?;
                fs::remove_file(&path)?;
            }
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let socket = UnixListener::bind(&path)?;
        let info = path.symlink_metadata()?;
        let listener = Self {
            socket,
            path,
            identity: (info.dev(), info.ino()),
        };
        fs::set_permissions(&listener.path, fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    pub(super) async fn accept(&mut self) -> io::Result<UnixStream> {
        let (stream, _) = self.socket.accept().await?;
        check_owner(stream.peer_cred()?.uid())?;
        Ok(stream)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Ok(info) = self.path.symlink_metadata() {
            if (info.dev(), info.ino()) == self.identity {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

pub(super) async fn connect(home: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(home.join(SOCKET)).await?;
    check_owner(stream.peer_cred()?.uid())?;
    Ok(stream)
}

#[test]
fn different_owner_is_refused() {
    let uid = rustix::process::geteuid().as_raw();
    assert_eq!(
        check_owner(uid ^ 1).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
}
