//! Local byte pipes for a dedicated, canonical kindling home.

use interprocess::os::windows::{
    named_pipe::{pipe_mode::Bytes, tokio::PipeListener, PipeListenerOptions},
    security_descriptor::SecurityDescriptor,
};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    io,
    os::windows::{ffi::OsStrExt, io::AsHandle},
    path::Path,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::windows::named_pipe::{ClientOptions, PipeMode},
};
use widestring::U16CString;
use win_custody::{current_user_sid_string, ObjectSecurityDescriptor, OwnedSid};

const ERROR_PIPE_BUSY: i32 = 231;
const SECURITY_ANONYMOUS: u32 = 0;

fn pipe_name(home: &Path) -> String {
    // Never interpolate path components into the pipe namespace or collapse
    // distinct Windows paths through a lossy Unicode conversion.
    let mut hash = Sha256::new();
    for unit in home.as_os_str().encode_wide() {
        hash.update(unit.to_le_bytes());
    }
    let mut name = String::from(r"\\.\pipe\kindling-restricted-");
    for byte in hash.finalize() {
        let _ = write!(name, "{byte:02x}");
    }
    name
}

fn bind_pipe(home: &Path, sddl: &str) -> io::Result<PipeListener<Bytes, Bytes>> {
    let sddl = U16CString::from_str(sddl).map_err(io::Error::other)?;
    // interprocess sets FILE_FLAG_FIRST_PIPE_INSTANCE on initial creation
    // and installs the next instance before handing a connection out.
    PipeListenerOptions::new()
        .path(Path::new(&pipe_name(home)))
        .accept_remote(false)
        .security_descriptor(Some(SecurityDescriptor::deserialize(&sddl)?))
        .create_tokio_duplex::<Bytes>()
}

fn verify_pipe(pipe: &impl AsHandle, user: &OwnedSid) -> io::Result<()> {
    // Query the connected handle. The name alone cannot authenticate its owner.
    // win-custody rejects missing/null DACLs and non-allow ACEs.
    let security = ObjectSecurityDescriptor::query_kernel_object(pipe)?;
    let owner = security.owner().map_err(io::Error::other)?;
    let dacl = security.dacl().map_err(io::Error::other)?;
    if !owner.matches(user)
        || dacl.len() != 1
        || !dacl
            .allowed_aces()
            .all(|ace| ace.flags() == 0 && ace.trustee_matches(user))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "restricted pipe must be owned by and accessible only to the current user",
        ));
    }
    Ok(())
}

pub(super) struct Listener {
    pipe: PipeListener<Bytes, Bytes>,
    sid: String,
}

impl Listener {
    pub(super) fn bind(home: &Path) -> io::Result<Self> {
        let sid = current_user_sid_string()?;
        let pipe = bind_pipe(home, &format!("O:{sid}D:P(A;;GRGW;;;{sid})"))?;
        Ok(Self { pipe, sid })
    }

    pub(super) async fn accept(
        &mut self,
    ) -> io::Result<impl AsyncRead + AsyncWrite + Send + Unpin + 'static> {
        let stream = self.pipe.accept().await?;
        verify_pipe(&stream, &OwnedSid::from_string(&self.sid)?)?;
        Ok(stream)
    }
}

pub(super) async fn connect(
    home: &Path,
) -> io::Result<impl AsyncRead + AsyncWrite + Send + Unpin + 'static> {
    let path = pipe_name(home);
    let mut options = ClientOptions::new();
    // Tokio also sets SECURITY_SQOS_PRESENT, preventing impersonation even
    // while opening a pipe whose security descriptor we have yet to check.
    options.security_qos_flags(SECURITY_ANONYMOUS);
    let mut retries = 20;
    let stream = loop {
        match options.open(&path) {
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && retries > 0 => {
                retries -= 1;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            result => break result?,
        }
    };
    verify_pipe(
        &stream,
        &OwnedSid::from_string(&current_user_sid_string()?)?,
    )?;
    if stream.info()?.mode != PipeMode::Byte {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "restricted pipe must use byte mode",
        ));
    }
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn local_name_preserves_distinct_non_unicode_homes() {
        let root = Path::new(r"C:\private");
        let name = |unit| pipe_name(&root.join(OsString::from_wide(&[unit])));
        assert!(name(0xd800).starts_with(r"\\.\pipe\kindling-restricted-"));
        assert_ne!(name(0xd800), name(0xd801));
    }

    #[tokio::test]
    async fn private_pipe_round_trips_and_reserves_the_name() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().canonicalize()?;
        let mut listener = Listener::bind(&home)?;
        assert!(Listener::bind(&home).is_err());
        for _ in 0..2 {
            let (mut server, mut client) = tokio::try_join!(listener.accept(), connect(&home))?;
            client.write_all(b"ping").await?;
            let mut bytes = [0; 4];
            server.read_exact(&mut bytes).await?;
            assert_eq!(&bytes, b"ping");
            server.write_all(b"pong").await?;
            client.read_exact(&mut bytes).await?;
            assert_eq!(&bytes, b"pong");
        }
        Ok(())
    }

    #[tokio::test]
    async fn client_rejects_an_extra_trustee_before_returning_a_stream() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let sid = current_user_sid_string()?;
        let sddl = format!("O:{sid}D:P(A;;GRGW;;;{sid})(A;;GR;;;BA)");
        let _pipe = bind_pipe(dir.path(), &sddl)?;
        let error = connect(dir.path()).await.err().expect("extra grant");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        Ok(())
    }

    #[tokio::test]
    async fn a_matching_trustee_does_not_substitute_for_the_owner() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let sid = current_user_sid_string()?;
        let _pipe = bind_pipe(dir.path(), &format!("O:{sid}D:P(A;;GR;;;WD)"))?;
        let stream = ClientOptions::new()
            .write(false)
            .open(pipe_name(dir.path()))?;
        let everyone = OwnedSid::from_string("S-1-1-0")?;
        let error = verify_pipe(&stream, &everyone).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        Ok(())
    }

    #[tokio::test]
    async fn busy_pipe_has_a_retry_limit() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let _listener = Listener::bind(dir.path())?;
        let _occupied = connect(dir.path()).await?;
        let result = tokio::time::timeout(Duration::from_secs(5), connect(dir.path())).await?;
        let error = result.err().expect("no free instance");
        assert_eq!(error.raw_os_error(), Some(ERROR_PIPE_BUSY));
        Ok(())
    }
}
