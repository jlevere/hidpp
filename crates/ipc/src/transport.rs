use serde::{Serialize, de::DeserializeOwned};
use std::{io, time::Duration};
use tarpc::{
    serde_transport, tokio_serde::formats::Bincode, tokio_util::codec::LengthDelimitedCodec,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Rpc = 1,
    Events = 2,
}

pub fn framed<S, In, Out>(io: S) -> serde_transport::Transport<S, In, Out, Bincode<In, Out>>
where
    S: AsyncRead + AsyncWrite,
    In: DeserializeOwned,
    Out: Serialize,
{
    let framed = LengthDelimitedCodec::builder()
        .max_frame_length(256 * 1024)
        .new_framed(io);
    serde_transport::new(framed, Bincode::default())
}

// Negotiate before deserializing any version-dependent enum, including tarpc method IDs.
async fn negotiate(io: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> io::Result<()> {
    io.write_all(b"HIDP").await?;
    io.write_u32(super::WIRE_VERSION).await?;
    let mut header = [0; 4];
    io.read_exact(&mut header).await?;
    if &header != b"HIDP" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected IPC protocol",
        ));
    }
    let peer = io.read_u32().await?;
    if peer != super::WIRE_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "HID++ IPC version mismatch: local {}, peer {peer}",
                super::WIRE_VERSION
            ),
        ));
    }
    Ok(())
}

pub async fn accept_channel(io: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> io::Result<Channel> {
    tokio::time::timeout(Duration::from_secs(3), async {
        negotiate(io).await?;
        match io.read_u8().await? {
            1 => Ok(Channel::Rpc),
            2 => Ok(Channel::Events),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown IPC channel",
            )),
        }
    })
    .await?
}

pub async fn open(channel: Channel) -> io::Result<Connection> {
    open_on(connect().await?, channel).await
}

pub async fn open_on(mut io: Connection, channel: Channel) -> io::Result<Connection> {
    tokio::time::timeout(Duration::from_secs(3), async {
        negotiate(&mut io).await?;
        io.write_u8(channel as u8).await?;
        Ok(io)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn rejects_incompatible_peers_before_decoding_rpc() -> io::Result<()> {
        let (mut client, mut server) = tokio::io::duplex(32);
        client.write_all(b"HIDP").await?;
        client.write_u32(super::super::WIRE_VERSION + 1).await?;
        assert!(
            matches!(accept_channel(&mut server).await, Err(e) if e.kind()==io::ErrorKind::InvalidData)
        );
        Ok(())
    }

    #[tokio::test]
    async fn negotiates_both_channels() -> io::Result<()> {
        for channel in [Channel::Rpc, Channel::Events] {
            let (mut client, mut server) = tokio::io::duplex(32);
            let (actual, ()) = tokio::try_join!(accept_channel(&mut server), async {
                negotiate(&mut client).await?;
                client.write_u8(channel as u8).await
            })?;
            assert_eq!(actual, channel);
        }
        Ok(())
    }
}
