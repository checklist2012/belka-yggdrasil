//! TURN over TLS and UDP use the same STUN messages. ChannelData is padded
//! to a four-byte boundary on a stream; each client gets a unique loopback
//! UDP socket, so the authenticated TURN server still owns its allocation.
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::UdpSocket,
    sync::Semaphore,
    time::timeout,
};

static CLIENTS: Semaphore = Semaphore::const_new(64);
const MAX_FRAME: usize = 65556;
const FRAME_TIMEOUT: Duration = Duration::from_secs(90);

pub async fn relay(
    client: impl AsyncRead + AsyncWrite + Unpin,
    initial: [u8; 8],
    target: SocketAddr,
    source: Ipv4Addr,
) -> io::Result<()> {
    let _slot = CLIENTS.try_acquire().map_err(io::Error::other)?;
    // Firefox rejects Allocate responses with a loopback XOR-MAPPED-ADDRESS.
    // Use a local LAN source without exposing the TURN backend on that address.
    let udp = UdpSocket::bind((source, 0)).await?;
    udp.connect(target).await?;
    let (mut reader, mut writer) = tokio::io::split(client);
    let upload = async {
        let mut frame = vec![0; MAX_FRAME];
        frame[..8].copy_from_slice(&initial);
        let mut prefix = 8;
        loop {
            let data_end = timeout(FRAME_TIMEOUT, async {
                if prefix == 0 {
                    reader.read_exact(&mut frame[..4]).await?;
                }
                let length = usize::from(u16::from_be_bytes([frame[2], frame[3]]));
                let (data_end, wire_end) = match frame[0] >> 6 {
                    0 if length % 4 == 0 => (length + 20, length + 20),
                    1 if prefix == 0 => (length + 4, (length + 7) & !3),
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid TURN frame",
                        ));
                    }
                };
                reader
                    .read_exact(&mut frame[prefix.max(4)..wire_end])
                    .await?;
                Ok(data_end)
            })
            .await??;
            udp.send(&frame[..data_end]).await?;
            prefix = 0;
        }
    };
    let download = async {
        let mut frame = vec![0; MAX_FRAME];
        loop {
            let length = udp.recv(&mut frame).await?;
            let wire_end = if length >= 4 && frame[0] >> 6 == 1 {
                (length + 3) & !3
            } else {
                length
            };
            frame[length..wire_end].fill(0);
            writer.write_all(&frame[..wire_end]).await?;
        }
    };
    tokio::select! {
        result = upload => result,
        result = download => result,
    }
}
