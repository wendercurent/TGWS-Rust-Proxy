use crate::config::{log_debug, log_warn, STATS};
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;
use std::io;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::{ready, Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;

pub const TLS_RECORD_HANDSHAKE: u8 = 0x16;
pub const TLS_RECORD_CCS: u8 = 0x14;
pub const TLS_RECORD_APPDATA: u8 = 0x17;

const CLIENT_RANDOM_OFFSET: usize = 11;
const CLIENT_RANDOM_LEN: usize = 32;
const SESSION_ID_OFFSET: usize = 44;
const SESSION_ID_LEN: usize = 32;

const TIMESTAMP_TOLERANCE: i64 = 120;
const TLS_APPDATA_MAX: usize = 16384;

const READ_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const READ_RECORD_TIMEOUT: Duration = Duration::from_secs(10);
const MASKING_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const CCS_FRAME: [u8; 6] = [0x14, 0x03, 0x03, 0x00, 0x01, 0x01];

const SH_RANDOM_OFF: usize = 11;
const SH_SESSID_OFF: usize = 44;
const SH_PUBKEY_OFF: usize = 89;

type HmacSha256 = Hmac<Sha256>;

pub struct FakeTlsStream {
    pub read: Box<dyn AsyncRead + Send + Unpin>,
    pub write: Box<dyn AsyncWrite + Send + Unpin>,
}

fn server_hello_template() -> Vec<u8> {
    let mut v = Vec::with_capacity(128);
    v.extend_from_slice(&[0x16, 0x03, 0x03, 0x00, 0x7a]);
    v.extend_from_slice(&[0x02, 0x00, 0x00, 0x76]);
    v.extend_from_slice(&[0x03, 0x03]);
    v.extend_from_slice(&[0u8; 32]);
    v.push(0x20);
    v.extend_from_slice(&[0u8; 32]);
    v.extend_from_slice(&[0x13, 0x01, 0x00]);
    v.extend_from_slice(&[0x00, 0x2e, 0x00]);
    v.extend_from_slice(&[0x00, 0x33, 0x00, 0x24, 0x00, 0x1d, 0x00, 0x20]);
    v.extend_from_slice(&[0u8; 32]);
    v.extend_from_slice(&[0x00, 0x2b, 0x00, 0x02, 0x03, 0x04]);
    v
}

fn verify_client_hello(data: &[u8], secret: &[u8]) -> Option<([u8; 32], [u8; 32], i64)> {
    if data.len() < 43 {
        return None;
    }
    if data[0] != TLS_RECORD_HANDSHAKE {
        return None;
    }
    if data[5] != 0x01 {
        return None;
    }

    let mut client_random = [0u8; 32];
    client_random
        .copy_from_slice(&data[CLIENT_RANDOM_OFFSET..CLIENT_RANDOM_OFFSET + CLIENT_RANDOM_LEN]);

    let mut zeroed = data.to_vec();
    for b in &mut zeroed[CLIENT_RANDOM_OFFSET..CLIENT_RANDOM_OFFSET + CLIENT_RANDOM_LEN] {
        *b = 0;
    }

    let mut mac = HmacSha256::new_from_slice(secret).ok()?;
    mac.update(&zeroed);
    let expected = mac.finalize().into_bytes();

    if expected[..28] != client_random[..28] {
        return None;
    }

    let mut ts_bytes = [0u8; 4];
    for i in 0..4 {
        ts_bytes[i] = client_random[28 + i] ^ expected[28 + i];
    }
    let timestamp = u32::from_le_bytes(ts_bytes) as i64;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if (now - timestamp).abs() > TIMESTAMP_TOLERANCE {
        return None;
    }

    let mut session_id = [0u8; 32];
    if data.len() >= SESSION_ID_OFFSET + SESSION_ID_LEN && data[43] == 0x20 {
        session_id.copy_from_slice(&data[SESSION_ID_OFFSET..SESSION_ID_OFFSET + SESSION_ID_LEN]);
    }

    Some((client_random, session_id, timestamp))
}

fn build_server_hello(secret: &[u8], client_random: &[u8; 32], session_id: &[u8; 32]) -> Vec<u8> {
    let mut sh = server_hello_template();
    debug_assert_eq!(sh.len(), 128);
    sh[SH_SESSID_OFF..SH_SESSID_OFF + 32].copy_from_slice(session_id);

    let mut pubkey = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut pubkey);
    sh[SH_PUBKEY_OFF..SH_PUBKEY_OFF + 32].copy_from_slice(&pubkey);

    let mut response = Vec::with_capacity(128 + 6 + 5 + 2100);
    response.extend_from_slice(&sh);
    response.extend_from_slice(&CCS_FRAME);

    let encrypted_size = 1900 + (rand::thread_rng().next_u32() % 201) as usize;
    let mut encrypted_data = vec![0u8; encrypted_size];
    rand::thread_rng().fill_bytes(&mut encrypted_data);
    response.push(TLS_RECORD_APPDATA);
    response.push(0x03);
    response.push(0x03);
    response.push((encrypted_size >> 8) as u8);
    response.push(encrypted_size as u8);
    response.extend_from_slice(&encrypted_data);

    let mut mac = HmacSha256::new_from_slice(secret).unwrap();
    mac.update(client_random);
    mac.update(&response);
    let server_random = mac.finalize().into_bytes();

    let mut final_bytes = response;
    final_bytes[SH_RANDOM_OFF..SH_RANDOM_OFF + 32].copy_from_slice(&server_random);
    final_bytes
}

enum RecordPhase {
    Header(usize),
    Data(usize),
    Skip(usize),
    End,
}

struct TlsRecordReader<R> {
    inner: R,
    header: [u8; 5],
    phase: RecordPhase,
}

impl<R> TlsRecordReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            header: [0; 5],
            phase: RecordPhase::Header(0),
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for TlsRecordReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if out.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }

        loop {
            let mut discard = [0; 512];
            let dst = match this.phase {
                RecordPhase::Header(used) => &mut this.header[used..],
                RecordPhase::Data(left) => out.initialize_unfilled_to(left.min(out.remaining())),
                RecordPhase::Skip(left) => &mut discard[..left.min(512)],
                RecordPhase::End => return Poll::Ready(Ok(())),
            };
            let mut chunk = ReadBuf::new(dst);
            ready!(Pin::new(&mut this.inner).poll_read(cx, &mut chunk))?;
            let n = chunk.filled().len();
            if n == 0 {
                if matches!(this.phase, RecordPhase::Header(0)) {
                    this.phase = RecordPhase::End;
                    return Poll::Ready(Ok(()));
                }
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated FakeTLS record",
                )));
            }
            this.phase = match this.phase {
                RecordPhase::Header(used) if used + n < 5 => RecordPhase::Header(used + n),
                RecordPhase::Header(_) => {
                    let len = u16::from_be_bytes([this.header[3], this.header[4]]) as usize;
                    match (this.header[0], len) {
                        (TLS_RECORD_APPDATA | TLS_RECORD_CCS, 0) => RecordPhase::Header(0),
                        (TLS_RECORD_APPDATA, _) => RecordPhase::Data(len),
                        (TLS_RECORD_CCS, _) => RecordPhase::Skip(len),
                        _ => RecordPhase::End,
                    }
                }
                RecordPhase::Skip(left) if left > n => RecordPhase::Skip(left - n),
                RecordPhase::Skip(_) => RecordPhase::Header(0),
                RecordPhase::Data(left) => {
                    this.phase = if left > n {
                        RecordPhase::Data(left - n)
                    } else {
                        RecordPhase::Header(0)
                    };
                    out.advance(n);
                    return Poll::Ready(Ok(()));
                }
                RecordPhase::End => unreachable!(),
            };
        }
    }
}

struct TlsRecordWriter<W> {
    inner: W,
    frame: Vec<u8>,
    written: usize,
}

impl<W: AsyncWrite + Unpin> TlsRecordWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            frame: Vec::new(),
            written: 0,
        }
    }

    fn poll_drain(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.written < self.frame.len() {
            let n = ready!(Pin::new(&mut self.inner).poll_write(cx, &self.frame[self.written..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.written += n;
        }
        self.frame.clear();
        self.written = 0;
        Poll::Ready(Ok(()))
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for TlsRecordWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let n = buf.len().min(TLS_APPDATA_MAX);
        if n == 0 {
            return Poll::Ready(Ok(0));
        }
        ready!(this.poll_drain(cx))?;
        let [hi, lo] = (n as u16).to_be_bytes();
        this.frame
            .extend_from_slice(&[TLS_RECORD_APPDATA, 3, 3, hi, lo]);
        this.frame.extend_from_slice(&buf[..n]);
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_drain(cx))?;
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_drain(cx))?;
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

pub async fn server_handshake(
    mut conn: TcpStream,
    first: u8,
    secret: &[u8],
    masking: &str,
    label: &str,
) -> Option<FakeTlsStream> {
    let mut hdr_rest = [0u8; 4];
    match tokio::time::timeout(READ_HANDSHAKE_TIMEOUT, conn.read_exact(&mut hdr_rest)).await {
        Ok(Ok(_)) => {}
        _ => {
            log_debug(&format!("[{}] incomplete TLS record header", label));
            return None;
        }
    }

    let mut tls_header = [0u8; 5];
    tls_header[0] = first;
    tls_header[1..5].copy_from_slice(&hdr_rest);
    let record_len = u16::from_be_bytes([tls_header[3], tls_header[4]]) as usize;

    let mut body = vec![0u8; record_len];
    match tokio::time::timeout(READ_RECORD_TIMEOUT, conn.read_exact(&mut body)).await {
        Ok(Ok(_)) => {}
        _ => {
            log_debug(&format!("[{}] incomplete TLS record body", label));
            return None;
        }
    }

    let mut client_hello = Vec::with_capacity(5 + record_len);
    client_hello.extend_from_slice(&tls_header);
    client_hello.extend_from_slice(&body);

    match verify_client_hello(&client_hello, secret) {
        Some((client_random, session_id, ts)) => {
            log_debug(&format!("[{}] Fake TLS handshake ok (ts={})", label, ts));
            let server_hello = build_server_hello(secret, &client_random, &session_id);
            if conn.write_all(&server_hello).await.is_err() {
                return None;
            }
            let _ = conn.flush().await;

            let (r, w) = tokio::io::split(conn);
            Some(FakeTlsStream {
                read: Box::new(TlsRecordReader::new(r)),
                write: Box::new(TlsRecordWriter::new(w)),
            })
        }
        None => {
            log_debug(&format!(
                "[{}] Fake TLS verify failed (size={} rec={}) -> masking",
                label,
                client_hello.len(),
                record_len
            ));
            proxy_to_masking_domain(conn, client_hello, masking, label).await;
            None
        }
    }
}

async fn proxy_to_masking_domain(conn: TcpStream, initial: Vec<u8>, domain: &str, label: &str) {
    let upstream = match tokio::time::timeout(
        MASKING_CONNECT_TIMEOUT,
        TcpStream::connect((domain, 443u16)),
    )
    .await
    {
        Ok(Ok(s)) => s,
        _ => {
            log_warn(&format!(
                "[{}] masking: cannot connect to {}:443",
                label, domain
            ));
            return;
        }
    };

    log_debug(&format!("[{}] masking -> {}:443", label, domain));
    STATS.connections_masked.fetch_add(1, Ordering::Relaxed);

    let mut upstream = upstream;
    if upstream.write_all(&initial).await.is_err() {
        return;
    }

    let (mut c_read, mut c_write) = tokio::io::split(conn);
    let (mut u_read, mut u_write) = tokio::io::split(upstream);

    let up = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut c_read, &mut u_write).await;
        let _ = u_write.shutdown().await;
    });
    let down = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut u_read, &mut c_write).await;
        let _ = c_write.shutdown().await;
    });

    let _ = tokio::join!(up, down);
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use tokio::io::duplex;

    #[tokio::test]
    async fn reader_resumes_at_every_wire_byte_after_pending() {
        let wire = [0x14, 3, 3, 0, 2, 1, 2, 0x17, 3, 3, 0, 3, 21, 22, 23];
        let (mut peer, stream) = duplex(32);
        let mut reader = TlsRecordReader::new(stream);
        let mut received = Vec::new();
        for byte in wire {
            peer.write_all(&[byte]).await.unwrap();
            let mut out = [0; 8];
            if let Some(result) = reader.read(&mut out).now_or_never() {
                let n = result.unwrap();
                assert!(n > 0, "unexpected EOF inside stream");
                received.extend_from_slice(&out[..n]);
            }
        }
        assert_eq!(received, [21, 22, 23]);
    }

    #[tokio::test]
    async fn reader_skips_empty_records_and_distinguishes_clean_from_truncated_eof() {
        let (mut peer, stream) = duplex(32);
        peer.write_all(&[0x17, 3, 3, 0, 0, 0x17, 3, 3, 0, 2, 7, 8])
            .await
            .unwrap();
        peer.shutdown().await.unwrap();
        let mut reader = TlsRecordReader::new(stream);
        let mut received = Vec::new();
        reader.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, [7, 8]);

        for partial in [&[0x17, 3][..], &[0x17, 3, 3, 0, 2, 7], &[0x14, 3, 3, 0, 1]] {
            let (mut peer, stream) = duplex(32);
            peer.write_all(partial).await.unwrap();
            peer.shutdown().await.unwrap();
            assert_eq!(
                TlsRecordReader::new(stream)
                    .read_to_end(&mut Vec::new())
                    .await
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::UnexpectedEof
            );
        }
    }

    #[tokio::test]
    async fn writer_preserves_payload_across_short_writes_and_record_boundaries() {
        let (stream, mut peer) = duplex(3);
        let mut writer = TlsRecordWriter::new(stream);
        let payload = vec![0x42; TLS_APPDATA_MAX + 3];
        let expected = [
            &[0x17, 3, 3, 0x40, 0][..],
            &payload[..TLS_APPDATA_MAX],
            &[0x17, 3, 3, 0, 3],
            &payload[TLS_APPDATA_MAX..],
            &[0x17, 3, 3, 0, 1, 0xaa],
        ]
        .concat();
        let (_, wire) = tokio::join!(
            async {
                writer.write_all(&payload).await.unwrap();
                writer.flush().await.unwrap();
                writer.write_all(&[0xaa]).await.unwrap();
                writer.shutdown().await.unwrap();
            },
            async {
                let mut wire = Vec::new();
                peer.read_to_end(&mut wire).await.unwrap();
                wire
            },
        );
        assert_eq!(wire.len(), expected.len());
        assert_eq!(wire, expected);
    }
}
