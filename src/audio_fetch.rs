//! Bounded HTTP bodies for fully buffered audio and manifests.
use std::time::Duration;
pub const MAX_AUDIO_BYTES: usize = 256 * 1024 * 1024;
pub static WHOLE_AUDIO: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub async fn body(mut response: reqwest::Response, limit: usize) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        response.content_length().is_none_or(|n| n <= limit as u64),
        "audio response exceeds size limit"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(20), response.chunk())
        .await
        .map_err(|_| anyhow::anyhow!("audio response stalled"))?
        .map_err(reqwest::Error::without_url)?
    {
        check_growth(bytes.len(), chunk.len(), limit)?;
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub fn check_growth(current: usize, additional: usize, limit: usize) -> anyhow::Result<()> {
    anyhow::ensure!(
        additional <= limit.saturating_sub(current) && current <= limit,
        "audio response exceeds size limit"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn growth_limit_rejects_overflow_and_oversize() {
        assert!(super::check_growth(8, 2, 10).is_ok());
        assert!(super::check_growth(8, 3, 10).is_err());
        assert!(super::check_growth(11, 0, 10).is_err());
        assert!(super::check_growth(1, usize::MAX, 10).is_err());
    }
}

#[cfg(test)]
mod http_tests {
    use std::io::{Read, Write};
    fn server(response: &'static [u8]) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = [0; 4096];
            let _ = socket.read(&mut request);
            let _ = socket.write_all(response);
        });
        format!("http://{address}/audio")
    }
    #[tokio::test]
    async fn unknown_length_chunked_body_ends_at_real_eof() {
        let url = server(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n");
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(url)
            .send()
            .await
            .unwrap();
        assert_eq!(super::body(response, 5).await.unwrap(), b"abcde");
    }
    #[tokio::test]
    async fn unknown_length_chunked_body_stops_at_limit() {
        let url = server(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\nabcdef\r\n0\r\n\r\n");
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(url)
            .send()
            .await
            .unwrap();
        assert!(super::body(response, 5).await.is_err());
    }
}
