//! Reading a file across a link (2.4.5 `environment/files.ts` `readAhead`).

use std::future::Future;

use futures::stream::{self, BoxStream, StreamExt};

/// The largest read: 4 MiB.
pub const REMOTE_CHUNK_BYTES: u64 = 4 * 1024 * 1024;
/// The first read, which goes alone.
pub const FIRST_CHUNK_BYTES: u64 = 256 * 1024;
/// Reads in flight at once after the first.
pub const READS_AHEAD: usize = 3;

/// The reads `read_ahead` makes for `length` bytes from `start`: the first small, each next doubling up to the largest,
/// halved until `READS_AHEAD` of them fit in `in_flight` bytes.
pub fn ranges(start: u64, length: u64, in_flight: Option<u64>) -> Vec<(u64, u64)> {
    let end = start.saturating_add(length);
    if end <= start {
        return Vec::new();
    }
    let mut largest = REMOTE_CHUNK_BYTES;
    if let Some(cap) = in_flight {
        while largest > 1 && largest * READS_AHEAD as u64 > cap {
            largest /= 2;
        }
    }
    let first = FIRST_CHUNK_BYTES.min(largest).min(end - start);
    let mut out = vec![(start, first)];
    let mut offset = start + first;
    let mut size = (FIRST_CHUNK_BYTES * 2).min(largest);
    while offset < end {
        let length = size.min(end - offset);
        out.push((offset, length));
        offset += length;
        size = (size * 2).min(largest);
    }
    out
}

/// `readAhead`: the first read goes alone, so the first bytes go out after one round trip; the rest have up to
/// `READS_AHEAD` in flight, emitted in order. Ends at the first short read or the first failure.
pub fn read_ahead<F, Fut, E>(start: u64, length: u64, in_flight: Option<u64>, read: F) -> BoxStream<'static, Result<Vec<u8>, E>>
where
    F: Fn(u64, u64) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Vec<u8>, E>> + Send + 'static,
    E: Send + 'static,
{
    let mut all = ranges(start, length, in_flight).into_iter();
    let Some(first) = all.next() else { return stream::empty().boxed() };
    let read = std::sync::Arc::new(read);
    let one = {
        let read = read.clone();
        move |(offset, length): (u64, u64)| {
            let pending = read(offset, length);
            async move { pending.await.map(|bytes| (bytes.len() < length as usize, bytes)) }
        }
    };
    let rest: Vec<(u64, u64)> = all.collect();
    stream::once((one.clone())(first))
        .chain(stream::iter(rest).map(one).buffered(READS_AHEAD))
        .scan(false, |ended, item| {
            if *ended {
                return futures::future::ready(None);
            }
            *ended = !matches!(item, Ok((false, _)));
            futures::future::ready(Some(item.map(|(_, bytes)| bytes)))
        })
        .filter(|item| futures::future::ready(!matches!(item, Ok(bytes) if bytes.is_empty())))
        .boxed()
}
