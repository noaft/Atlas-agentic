//! Interruptible HTTP inference. Outbound summary batches share one local runtime.
use super::sse::{read_sse, SseEvent};
use std::{io::Cursor, time::Duration};

const INTERRUPTED: &str = "Inference interrupted";
const MAX_FRAME: usize = 64 * 1024 * 1024;

pub(super) fn read_response(
    build: impl FnOnce(reqwest::Client) -> reqwest::RequestBuilder,
    provider: &str,
    timeout: Option<Duration>,
    interrupted: &dyn Fn() -> bool,
    on_event: &mut dyn FnMut(SseEvent) -> Result<bool, String>,
) -> Result<(), String> {
    if interrupted() {
        return Err(INTERRUPTED.into());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Could not initialize inference transport")?;
    runtime.block_on(async {
        let mut client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never());
        if let Some(timeout) = timeout { client = client.timeout(timeout); }
        let client = client.build().map_err(|_| "Could not initialize inference client")?;
        let response = tokio::select! {
            biased;
            _ = cancelled(interrupted) => return Err(INTERRUPTED.into()),
            result = build(client).send() => result.map_err(|e| super::retry::transport_error(provider, "stream request", &e))?,
        };
        if !response.status().is_success() {
            return Err(super::retry::http_error(provider, "stream request", response.status()));
        }
        let mut response = response;
        let mut frames = Frames::default();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancelled(interrupted) => return Err(INTERRUPTED.into()),
                result = response.chunk() => result.map_err(|e| super::retry::transport_error(provider, "stream read", &e))?,
            };
            match chunk {
                Some(bytes) => if !frames.push(&bytes, on_event)? {return Ok(());},
                None => {frames.finish(on_event)?; return Ok(());}
            }
        }
    })
}
pub(super) enum JsonOperation {
    TokenCount,
    Summary,
}

/// Poll cancellation while awaiting both response headers and each JSON body chunk.
pub(super) fn read_json_response<T: serde::de::DeserializeOwned>(
    build: impl FnOnce(reqwest::Client) -> reqwest::RequestBuilder,
    provider: &str,
    operation: JsonOperation,
    interrupted: &dyn Fn() -> bool,
) -> Result<T, String> {
    let (operation, interruption, byte_limit) = match operation {
        JsonOperation::TokenCount => ("token count", "Token counting interrupted", 64 * 1024),
        JsonOperation::Summary => ("summary", "Summarization interrupted", MAX_FRAME),
    };
    if interrupted() {
        return Err(interruption.into());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| format!("Could not initialize {operation} transport"))?;
    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(120))
            .build().map_err(|_| format!("Could not initialize {operation} client"))?;
        let mut response = tokio::select! {
            biased;
            _ = cancelled(interrupted) => return Err(interruption.into()),
            result = build(client).send() => result.map_err(|e| super::retry::transport_error(provider, operation, &e))?,
        };
        if !response.status().is_success() {
            return Err(super::retry::http_error(provider, operation, response.status()));
        }
        let mut bytes = Vec::new();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancelled(interrupted) => return Err(interruption.into()),
                result = response.chunk() => result.map_err(|e| super::retry::transport_error(provider, &format!("{operation} read"), &e))?,
            };
            let Some(chunk) = chunk else { break };
            if bytes.len().saturating_add(chunk.len()) > byte_limit {
                return Err(format!("{provider} {operation} response exceeds the size limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        let response = serde_json::from_slice(&bytes).map_err(|_| format!("{provider} {operation} response was invalid"))?;
        if interrupted() {
            return Err(interruption.into());
        }
        Ok(response)
    })
}

/// Poll all admitted summary requests on one thread. No detached task owns the
/// caller's cancellation predicate, and all requests finish/drop before return.
pub(super) fn read_json_batch_response<T: serde::de::DeserializeOwned>(
    count: usize,
    build: impl FnOnce(reqwest::Client) -> Vec<reqwest::RequestBuilder>,
    provider: &str,
    interrupted: &dyn Fn() -> bool,
) -> Vec<Result<T, String>> {
    use std::{
        future::{poll_fn, Future},
        task::Poll,
    };
    let errors = |error: &str| (0..count).map(|_| Err(error.to_owned())).collect();
    if count == 0 {
        return vec![];
    }
    if interrupted() {
        return errors("Summarization interrupted");
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return errors("Could not initialize summary transport");
    };
    runtime.block_on(async {
        let Ok(client) = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(120))
            .build()
        else {
            return errors("Could not initialize summary client");
        };
        let requests = build(client);
        if requests.len() != count {
            return errors("Invalid summary batch request count");
        }
        let mut pending = requests
            .into_iter()
            .map(|request| {
                Some(Box::pin(read_summary_request::<T>(
                    request,
                    provider,
                    interrupted,
                )))
            })
            .collect::<Vec<_>>();
        let mut results = (0..count).map(|_| None).collect::<Vec<_>>();
        poll_fn(|cx| {
            for (i, future) in pending.iter_mut().enumerate() {
                if let Some(active) = future {
                    if let Poll::Ready(result) = active.as_mut().poll(cx) {
                        results[i] = Some(result);
                        *future = None;
                    }
                }
            }
            if pending.iter().all(Option::is_none) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        results
            .into_iter()
            .map(|r| r.expect("every admitted summary completed"))
            .collect()
    })
}
async fn read_summary_request<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
    provider: &str,
    interrupted: &dyn Fn() -> bool,
) -> Result<T, String> {
    if interrupted() {
        return Err("Summarization interrupted".into());
    }
    let mut response = tokio::select! {biased;
        _=cancelled(interrupted)=>return Err("Summarization interrupted".into()),
        response=request.send()=>response.map_err(|e|super::retry::transport_error(provider,"summary",&e))?,
    };
    if !response.status().is_success() {
        return Err(super::retry::http_error(
            provider,
            "summary",
            response.status(),
        ));
    }
    let mut bytes = vec![];
    loop {
        let chunk = tokio::select! {biased;
            _=cancelled(interrupted)=>return Err("Summarization interrupted".into()),
            chunk=response.chunk()=>chunk.map_err(|e|super::retry::transport_error(provider,"summary read",&e))?,
        };
        let Some(chunk) = chunk else {
            break;
        };
        if bytes.len().saturating_add(chunk.len()) > MAX_FRAME {
            return Err(format!(
                "{provider} summary response exceeds the size limit"
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if interrupted() {
        return Err("Summarization interrupted".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| format!("{provider} summary response was invalid"))
}

async fn cancelled(interrupted: &dyn Fn() -> bool) {
    while !interrupted() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Buffer through blank lines before passing complete UTF-8 frames to the shared decoder.
#[derive(Default)]
struct Frames {
    bytes: Vec<u8>,
    line_start: usize,
}
impl Frames {
    fn push(
        &mut self,
        bytes: &[u8],
        on_event: &mut dyn FnMut(SseEvent) -> Result<bool, String>,
    ) -> Result<bool, String> {
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.bytes.len().saturating_add(part.len()) > MAX_FRAME {
                return Err("Provider stream event exceeds the size limit".into());
            }
            self.bytes.extend_from_slice(part);
            if part.last() == Some(&b'\n') {
                let line = &self.bytes[self.line_start..];
                if line == b"\n" || line == b"\r\n" {
                    if !self.finish(on_event)? {
                        return Ok(false);
                    }
                } else {
                    self.line_start = self.bytes.len();
                }
            }
        }
        Ok(true)
    }
    fn finish(
        &mut self,
        on_event: &mut dyn FnMut(SseEvent) -> Result<bool, String>,
    ) -> Result<bool, String> {
        let mut more = true;
        read_sse(&mut Cursor::new(&self.bytes), &mut |event| {
            more = on_event(event)?;
            Ok(more)
        })?;
        self.bytes.clear();
        self.line_start = 0;
        Ok(more)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_chunks_preserve_utf8_crlf_multiple_frames_and_eof() {
        let wire = "event: message\r\ndata: é🌍\r\ndata: second\r\n\r\ndata: next\n\ndata: eof";
        let mut frames = Frames::default();
        let mut seen = Vec::new();
        let mut capture = |event: SseEvent| {
            seen.push((event.event, event.data));
            Ok(true)
        };
        for byte in wire.as_bytes() {
            assert!(frames.push(&[*byte], &mut capture).unwrap());
        }
        frames.finish(&mut capture).unwrap();
        assert_eq!(
            seen,
            [
                (Some("message".into()), "é🌍\nsecond".into()),
                (None, "next".into()),
                (None, "eof".into())
            ]
        );
    }
    #[test]
    fn terminal_event_does_not_deliver_following_frame() {
        let mut frames = Frames::default();
        let mut count = 0;
        assert!(!frames
            .push(b"data: done\n\ndata: hidden\n\n", &mut |_| {
                count += 1;
                Ok(false)
            })
            .unwrap());
        assert_eq!(count, 1);
    }
}
