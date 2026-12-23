use std::io::{Error, ErrorKind, Result};

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_LINE_BYTES: u64 = 4 * 1024;
const MAX_TRAILER_LINES: usize = 64;
const MAX_CHUNK_SIZE_DIGITS: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFraming {
    Length(u64),
    Chunked,
}

fn values<'a>(headers: &'a [(String, String)], wanted: &'a str) -> impl Iterator<Item = &'a str> {
    headers.iter().filter(move |(name, _)| name.eq_ignore_ascii_case(wanted)).map(|(_, value)| value.as_str())
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

impl BodyFraming {
    pub fn of(headers: &[(String, String)]) -> Option<Self> {
        let hides_framing = values(headers, "connection").flat_map(|value| value.split(',')).any(|token| {
            let token = token.trim();
            token.eq_ignore_ascii_case("content-length") || token.eq_ignore_ascii_case("transfer-encoding")
        });
        if hides_framing {
            return None;
        }
        let mut encodings = values(headers, "transfer-encoding");
        let mut lengths = values(headers, "content-length");
        match (encodings.next(), lengths.next()) {
            (None, None) => Some(Self::Length(0)),
            (None, Some(length)) if lengths.next().is_none() && is_digits(length) => {
                length.parse().ok().map(Self::Length)
            }
            (Some(encoding), None) if encodings.next().is_none() && encoding.eq_ignore_ascii_case("chunked") => {
                Some(Self::Chunked)
            }
            _ => None,
        }
    }

    pub async fn forward<R, W>(self, client: &mut R, upstream: &mut W) -> Result<()>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        match self {
            Self::Length(length) => copy_exactly(client, upstream, length).await,
            Self::Chunked => forward_chunks(client, upstream).await,
        }
    }
}

fn malformed() -> Error {
    Error::new(ErrorKind::InvalidData, "malformed request body")
}

async fn copy_exactly<R, W>(client: &mut R, upstream: &mut W, length: u64) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let copied = tokio::io::copy(&mut client.take(length), upstream).await?;
    if copied == length { Ok(()) } else { Err(ErrorKind::UnexpectedEof.into()) }
}

async fn read_line<R: AsyncBufRead + Unpin>(client: &mut R) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    client.take(MAX_LINE_BYTES).read_until(b'\n', &mut line).await?;
    match line.strip_suffix(b"\r\n") {
        Some(content) => Ok(content.to_vec()),
        None => Err(malformed()),
    }
}

fn chunk_size(line: &[u8]) -> Option<u64> {
    let digits = line.split(|b| *b == b';').next()?.trim_ascii_end();
    let valid = !digits.is_empty() && digits.len() <= MAX_CHUNK_SIZE_DIGITS && digits.iter().all(u8::is_ascii_hexdigit);
    if !valid {
        return None;
    }
    u64::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

async fn forward_chunks<R, W>(client: &mut R, upstream: &mut W) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    loop {
        let size = chunk_size(&read_line(client).await?).ok_or_else(malformed)?;
        if size == 0 {
            skip_trailers(client).await?;
            return upstream.write_all(b"0\r\n\r\n").await;
        }
        upstream.write_all(format!("{size:x}\r\n").as_bytes()).await?;
        copy_exactly(client, upstream, size).await?;
        if !read_line(client).await?.is_empty() {
            return Err(malformed());
        }
        upstream.write_all(b"\r\n").await?;
    }
}

async fn skip_trailers<R: AsyncBufRead + Unpin>(client: &mut R) -> Result<()> {
    for _ in 0..MAX_TRAILER_LINES {
        if read_line(client).await?.is_empty() {
            return Ok(());
        }
    }
    Err(malformed())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framing(headers: &[(&str, &str)]) -> Option<BodyFraming> {
        let headers: Vec<_> = headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
        BodyFraming::of(&headers)
    }

    async fn forwarded(framing: BodyFraming, input: &str) -> (Result<()>, String, String) {
        let mut client = input.as_bytes();
        let mut upstream = Vec::new();
        let result = framing.forward(&mut client, &mut upstream).await;
        (result, String::from_utf8(upstream).unwrap(), String::from_utf8(client.to_vec()).unwrap())
    }

    #[test]
    fn framing_comes_from_one_unambiguous_header() {
        assert_eq!(framing(&[("Host", "a")]), Some(BodyFraming::Length(0)));
        assert_eq!(framing(&[("content-length", "12")]), Some(BodyFraming::Length(12)));
        assert_eq!(framing(&[("Transfer-Encoding", "Chunked")]), Some(BodyFraming::Chunked));
    }

    #[test]
    fn ambiguous_or_hidden_framing_is_refused() {
        let cases: [&[(&str, &str)]; 8] = [
            &[("Content-Length", "1"), ("Transfer-Encoding", "chunked")],
            &[("Content-Length", "1"), ("content-length", "2")],
            &[("Content-Length", "+1")],
            &[("Content-Length", "1, 1")],
            &[("Content-Length", "99999999999999999999999")],
            &[("Transfer-Encoding", "gzip, chunked")],
            &[("Transfer-Encoding", "chunked"), ("Transfer-Encoding", "identity")],
            &[("Transfer-Encoding", "chunked"), ("Connection", "close, Transfer-Encoding")],
        ];
        for headers in cases {
            assert_eq!(framing(headers), None, "{headers:?}");
        }
    }

    #[tokio::test]
    async fn only_the_declared_length_is_forwarded() {
        let (result, sent, left) = forwarded(BodyFraming::Length(4), "bodyGET /admin").await;
        assert!(result.is_ok());
        assert_eq!((sent.as_str(), left.as_str()), ("body", "GET /admin"));
        assert!(forwarded(BodyFraming::Length(9), "short").await.0.is_err());
    }

    #[tokio::test]
    async fn chunks_are_forwarded_up_to_the_last_one() {
        let input = "4;x=y\r\nwiki\r\nA\r\n0123456789\r\n0\r\nTrailer: 1\r\n\r\nGET /admin";
        let (result, sent, left) = forwarded(BodyFraming::Chunked, input).await;
        assert!(result.is_ok());
        assert_eq!(sent, "4\r\nwiki\r\na\r\n0123456789\r\n0\r\n\r\n");
        assert_eq!(left, "GET /admin");
    }

    #[tokio::test]
    async fn malformed_chunks_are_refused() {
        for input in ["zz\r\n", "\r\n", "4\nwiki\r\n", "4\r\nwikiXX\r\n", "-1\r\n", "1000000000000000\r\n", "4\r\nwi"] {
            assert!(forwarded(BodyFraming::Chunked, input).await.0.is_err(), "{input:?}");
        }
        let endless = format!("0\r\n{}", "a: b\r\n".repeat(MAX_TRAILER_LINES + 1));
        assert!(forwarded(BodyFraming::Chunked, &endless).await.0.is_err());
    }
}
