//! 送信待ちのデータ。
//!
//! 相手が受け取らないあいだ（フロー制御で止まった機器、読み取りをやめたサーバーなど）、送信を待つと、
//! 受信も「閉じる」の指示も処理できなくなり、タブが固まる。そこで、送るデータはいったんここに溜め、
//! 書き込める分だけを、受信や指示と並行して送る。
//!
//! 溜められる量には上限がある。相手が受け取らないまま上限を超えたら、接続を切る（メモリを使い切らない）。

use std::collections::VecDeque;
use std::time::Duration;

use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::TerminalError;

/// 送信待ちにできる量の上限。
pub(crate) const MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;

/// 閉じるときに、送信待ちの残りを送りきるのを待つ時間。
pub(crate) const FLUSH_ON_CLOSE: Duration = Duration::from_secs(1);

/// 上限を超えたときのエラー。
pub(crate) fn overflow_error(limit: usize) -> TerminalError {
    TerminalError::Disconnected(format!(
        "接続先が受け取らないまま、送信待ちのデータが{}MBを超えたため、切断しました",
        limit / 1024 / 1024
    ))
}

#[derive(Debug)]
pub(crate) struct Outbox {
    pending: VecDeque<u8>,
    limit: usize,
}

impl Outbox {
    pub(crate) fn new() -> Self {
        Self::with_limit(MAX_PENDING_BYTES)
    }

    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            pending: VecDeque::new(),
            limit,
        }
    }

    /// 送信待ちに加える。上限を超えるなら、加えずにエラー。
    pub(crate) fn push(&mut self, data: &[u8]) -> Result<(), TerminalError> {
        if self.pending.len().saturating_add(data.len()) > self.limit {
            return Err(overflow_error(self.limit));
        }
        self.pending.extend(data);
        Ok(())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// 次に送る、ひと続きの部分。
    pub(crate) fn front(&self) -> &[u8] {
        self.pending.as_slices().0
    }

    /// 先頭の `n` バイトを、送ったものとして取り除く。
    pub(crate) fn consume(&mut self, n: usize) {
        self.pending.drain(..n.min(self.pending.len()));
    }

    /// 閉じる前に、残りを送りきる。`within` を過ぎたら、あきらめる（閉じる操作を待たせない）。
    pub(crate) async fn flush<W: AsyncWrite + Unpin>(&mut self, writer: &mut W, within: Duration) {
        let _ = tokio::time::timeout(within, async {
            while !self.is_empty() {
                match writer.write(self.front()).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => self.consume(n),
                }
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_comes_out_in_the_order_it_went_in_even_when_sent_in_pieces() {
        let mut outbox = Outbox::new();
        assert!(outbox.is_empty());
        outbox.push(b"hello ").unwrap();
        outbox.push(b"world").unwrap();
        let mut sent = Vec::new();
        while !outbox.is_empty() {
            // 一度に送れるのは、3バイトまでとする。
            let n = outbox.front().len().min(3);
            sent.extend_from_slice(&outbox.front()[..n]);
            outbox.consume(n);
            // 途中で、さらに加わってもよい。
            if sent.len() == 3 {
                outbox.push(b"!").unwrap();
            }
        }
        assert_eq!(sent, b"hello world!");
    }

    #[test]
    fn more_than_the_limit_is_refused_and_what_was_queued_is_kept() {
        let mut outbox = Outbox::with_limit(8);
        outbox.push(b"12345").unwrap();
        let err = outbox.push(b"6789").unwrap_err();
        assert!(matches!(err, TerminalError::Disconnected(_)), "{err:?}");
        assert!(err.to_string().contains("送信待ち"), "{err}");
        assert_eq!(outbox.front(), b"12345");
        // 送って空きができれば、また加えられる。
        outbox.consume(2);
        outbox.push(b"6789").unwrap();
        outbox.consume(100);
        assert!(outbox.is_empty());
    }
}
