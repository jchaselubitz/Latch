//! Length-prefixed LAN record carrier and the shared LAN address rule.

use std::net::IpAddr;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::error::io_error;
use super::{LinkError, RecordIo, MAX_RECORD_BYTES};

/// Whether `address` is in a range a phone and a Mac can share without
/// routing: IPv4 private (RFC 1918) or link-local, and IPv6 unique-local
/// (`fc00::/7`) or link-local (`fe80::/10`).
///
/// This is the one rule on both sides of the LAN path: the Mac advertises
/// only such addresses, and the phone connects only to them, so a Bonjour TXT
/// record cannot point the phone off-LAN (public, loopback, CGNAT, or
/// IPv4-mapped addresses are all refused).
pub fn is_shareable_lan_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Length-prefixed LAN carrier using the same authenticated protocol.
///
/// Receiving is cancel-safe: partial frames stay in `buffer` across a dropped
/// `recv_record` future, so a `select!` that races a read with a write never
/// loses bytes.
pub struct LanRecordIo<T> {
    stream: T,
    buffer: Vec<u8>,
}

impl<T> LanRecordIo<T> {
    /// Wraps an accepted or connected LAN TCP stream.
    pub fn new(stream: T) -> Self {
        Self {
            stream,
            buffer: Vec::with_capacity(MAX_RECORD_BYTES + 2),
        }
    }

    fn framed(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        if self.buffer.len() < 2 {
            return Ok(None);
        }
        let length = u16::from_be_bytes([self.buffer[0], self.buffer[1]]) as usize;
        if length == 0 || length > MAX_RECORD_BYTES {
            return Err(LinkError::Limit("invalid LAN record length"));
        }
        if self.buffer.len() < 2 + length {
            return Ok(None);
        }
        let record = self.buffer[2..2 + length].to_vec();
        self.buffer.drain(..2 + length);
        Ok(Some(record))
    }
}

#[async_trait]
impl<T> RecordIo for LanRecordIo<T>
where
    T: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    async fn send_record(&mut self, record: Vec<u8>) -> Result<(), LinkError> {
        let length =
            u16::try_from(record.len()).map_err(|_| LinkError::Limit("oversized LAN record"))?;
        self.stream
            .write_all(&length.to_be_bytes())
            .await
            .map_err(io_error)?;
        self.stream.write_all(&record).await.map_err(io_error)?;
        self.stream.flush().await.map_err(io_error)
    }

    async fn recv_record(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        loop {
            if let Some(record) = self.framed()? {
                return Ok(Some(record));
            }
            let mut chunk = [0_u8; 16 * 1024];
            let read = self.stream.read(&mut chunk).await.map_err(io_error)?;
            if read == 0 {
                if self.buffer.is_empty() {
                    return Ok(None);
                }
                return Err(LinkError::Io("LAN record truncated".into()));
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    async fn close(&mut self) -> Result<(), LinkError> {
        self.stream.shutdown().await.map_err(io_error)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn lan_records_survive_a_cancelled_receive() {
        let (client, server) = tokio::io::duplex(1024);
        let mut writer = LanRecordIo::new(client);
        let mut reader = LanRecordIo::new(server);
        let first = vec![1_u8; 3000];
        let second = vec![2_u8; 5];
        let expected = vec![first.clone(), second.clone()];
        let writing = tokio::spawn(async move {
            writer.send_record(first).await.unwrap();
            writer.send_record(second).await.unwrap();
            writer
        });
        // Cancel the receive repeatedly mid-frame: a cancel-unsafe reader
        // would lose the prefix or a partial body.
        let mut received = Vec::new();
        while received.len() < 2 {
            match tokio::time::timeout(Duration::from_micros(50), reader.recv_record()).await {
                Ok(Ok(Some(record))) => received.push(record),
                Ok(Ok(None)) => panic!("unexpected EOF"),
                Ok(Err(error)) => panic!("{error}"),
                Err(_) => continue,
            }
        }
        assert_eq!(received, expected);
        let _ = writing.await.unwrap();
    }

    #[test]
    fn only_private_unique_local_and_link_local_addresses_are_shareable() {
        for address in [
            "192.168.1.20",
            "10.0.0.5",
            "172.16.4.1",
            "172.31.255.254",
            "169.254.10.2",
            "fd12:3456::1",
            "fc00::1",
            "fe80::1",
            "febf::1",
        ] {
            assert!(
                is_shareable_lan_address(address.parse().unwrap()),
                "{address} should be shareable"
            );
        }
        for address in [
            "8.8.8.8",
            "172.32.0.1",
            "127.0.0.1",
            "0.0.0.0",
            "100.64.0.1",
            "255.255.255.255",
            "2001:4860:4860::8888",
            "::1",
            "::",
            "fec0::1",
            "ff02::1",
            "::ffff:192.168.1.20",
        ] {
            assert!(
                !is_shareable_lan_address(address.parse().unwrap()),
                "{address} should not be shareable"
            );
        }
    }
}
