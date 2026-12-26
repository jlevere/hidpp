use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};
use tokio::net::{UnixListener, UnixStream};

pub type Connection = UnixStream;
pub type Incoming = UnixStream;

fn directory() -> io::Result<PathBuf> {
    std::env::var_os("HIDPP_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config/hidpp/run")))
        .filter(|p| p.is_absolute())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "set HOME or an absolute HIDPP_RUNTIME_DIR",
            )
        })
}

fn check_private(dir: &Path) -> io::Result<()> {
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir()
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "expected a private, user-owned runtime directory: {}",
                dir.display()
            ),
        ));
    }
    Ok(())
}

pub(super) async fn connect() -> io::Result<Connection> {
    let dir = directory()?;
    check_private(&dir)?;
    UnixStream::connect(dir.join("hidppd.sock")).await
}

pub struct Listener {
    socket: UnixListener,
    path: PathBuf,
    _lock: fs::File,
}

impl Listener {
    pub fn bind() -> io::Result<Self> {
        Self::bind_in(&directory()?)
    }

    fn bind_in(dir: &Path) -> io::Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        check_private(dir)?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("hidppd.lock"))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => {
                io::Error::new(io::ErrorKind::AddrInUse, "hidppd already running")
            }
            fs::TryLockError::Error(e) => e,
        })?;
        let path = dir.join("hidppd.sock");
        // Only the lock holder may clean up a socket left behind by a crash.
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket())
        {
            fs::remove_file(&path)?;
        }
        let socket = UnixListener::bind(&path)?;
        Ok(Self {
            socket,
            path,
            _lock: lock,
        })
    }

    pub async fn accept(&mut self) -> io::Result<Incoming> {
        let (socket, _) = self.socket.accept().await?;
        Ok(socket)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn prevents_duplicate_servers_and_recovers_stale_socket() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("run");
        let first = Listener::bind_in(&dir)?;
        assert!(matches!(Listener::bind_in(&dir), Err(e) if e.kind()==io::ErrorKind::AddrInUse));
        let path = first.path.clone();
        assert!(path.exists());
        drop(first);
        assert!(!path.exists());
        drop(UnixListener::bind(&path)?);
        let _server = Listener::bind_in(&dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn refuses_shared_directories_and_preserves_ordinary_files() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755))?;
        assert!(
            matches!(Listener::bind_in(dir), Err(e) if e.kind()==io::ErrorKind::PermissionDenied)
        );
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        let path = dir.join("hidppd.sock");
        fs::write(&path, "keep")?;
        assert!(Listener::bind_in(dir).is_err());
        assert_eq!(fs::read_to_string(path)?, "keep");
        Ok(())
    }
}
