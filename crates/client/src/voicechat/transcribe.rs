//! The transcription tap (docs/design/M9-voice-chat.md §10): the capture worker hands the local
//! microphone — 16 kHz mono, cut into VAD segments regardless of push-to-talk — to a
//! [`Transcriber`] on its own low-priority thread. Text comes back as [`TranscriptEvent`]s.
//!
//! Shipped now: [`NullTranscriber`] (default) and [`SegmentLogTranscriber`]
//! (`OPENHL_TRANSCRIBE=log`), which proves the plumbing by emitting one placeholder final per
//! segment. The real recogniser (CPU-only streaming zipformer, packaged model) plugs in behind
//! the same trait; audio never leaves the machine for transcription.

use std::sync::mpsc::{Receiver, Sender, TryRecvError};

/// Text from the local player's speech.
#[derive(bevy::prelude::Message, Clone, Debug, PartialEq)]
pub enum TranscriptEvent {
    /// Best guess so far for segment `id` (replaces the previous partial).
    Partial { id: u64, text: String },
    /// Final text for segment `id`; `start_s`/`end_s` are seconds since capture started.
    Final { id: u64, text: String, start_s: f32, end_s: f32 },
}

/// A streaming speech-to-text engine fed by the capture worker.
pub trait Transcriber: Send {
    fn name(&self) -> &'static str;
    fn begin_segment(&mut self, id: u64, start_s: f32);
    /// 16 kHz mono samples, -1..1, in arrival order (10–20 ms chunks).
    fn accept(&mut self, id: u64, pcm16k: &[f32]);
    fn end_segment(&mut self, id: u64, end_s: f32);
    /// Events produced since the last poll.
    fn poll(&mut self) -> Vec<TranscriptEvent>;
}

/// Does nothing (transcription off).
pub struct NullTranscriber;

impl Transcriber for NullTranscriber {
    fn name(&self) -> &'static str {
        "off"
    }
    fn begin_segment(&mut self, _: u64, _: f32) {}
    fn accept(&mut self, _: u64, _: &[f32]) {}
    fn end_segment(&mut self, _: u64, _: f32) {}
    fn poll(&mut self) -> Vec<TranscriptEvent> {
        vec![]
    }
}

/// Placeholder engine: a partial every second of speech and one final per segment, carrying the
/// segment's duration instead of words.
#[derive(Default)]
pub struct SegmentLogTranscriber {
    start: f32,
    samples: usize,
    out: Vec<TranscriptEvent>,
}

impl Transcriber for SegmentLogTranscriber {
    fn name(&self) -> &'static str {
        "segment-log (placeholder)"
    }
    fn begin_segment(&mut self, _: u64, start_s: f32) {
        self.start = start_s;
        self.samples = 0;
    }
    fn accept(&mut self, id: u64, pcm16k: &[f32]) {
        let before = self.samples / 16_000;
        self.samples += pcm16k.len();
        if self.samples / 16_000 > before {
            self.out.push(TranscriptEvent::Partial { id, text: format!("<speech {} s…>", self.samples / 16_000) });
        }
    }
    fn end_segment(&mut self, id: u64, end_s: f32) {
        let secs = self.samples as f32 / 16_000.0;
        self.out.push(TranscriptEvent::Final { id, text: format!("<speech {secs:.2} s>"), start_s: self.start, end_s });
    }
    fn poll(&mut self) -> Vec<TranscriptEvent> {
        std::mem::take(&mut self.out)
    }
}

/// From env `OPENHL_TRANSCRIBE` (`log` = placeholder; anything else / unset = off).
pub fn from_env() -> Box<dyn Transcriber> {
    match std::env::var("OPENHL_TRANSCRIBE").ok().as_deref() {
        Some("log") => Box::new(SegmentLogTranscriber::default()),
        _ => Box::new(NullTranscriber),
    }
}

/// What the capture worker sends the transcriber thread.
pub enum Tap {
    Begin(u64, f32),
    Audio(u64, Vec<f32>),
    End(u64, f32),
}

/// Runs `engine` on its own below-normal-priority thread; returns the tap sender.
pub fn spawn(mut engine: Box<dyn Transcriber>, events: Sender<TranscriptEvent>) -> Option<Sender<Tap>> {
    let (tx, rx): (Sender<Tap>, Receiver<Tap>) = std::sync::mpsc::channel();
    let name = engine.name();
    std::thread::Builder::new()
        .name("voice-transcribe".into())
        .spawn(move || {
            super::capture::lower_thread_priority();
            loop {
                let msg = match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(m) => Some(m),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };
                match msg {
                    Some(Tap::Begin(id, t)) => engine.begin_segment(id, t),
                    Some(Tap::Audio(id, pcm)) => engine.accept(id, &pcm),
                    Some(Tap::End(id, t)) => engine.end_segment(id, t),
                    None => {}
                }
                for e in engine.poll() {
                    if events.send(e).is_err() {
                        return;
                    }
                }
                // Drain whatever queued meanwhile without blocking.
                loop {
                    match rx.try_recv() {
                        Ok(Tap::Begin(id, t)) => engine.begin_segment(id, t),
                        Ok(Tap::Audio(id, pcm)) => engine.accept(id, &pcm),
                        Ok(Tap::End(id, t)) => engine.end_segment(id, t),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => return,
                    }
                }
            }
        })
        .ok()?;
    bevy::log::info!("voice: transcription tap on ({name}, own thread, below-normal priority)");
    Some(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_log_emits_partials_and_a_final() {
        let mut t = SegmentLogTranscriber::default();
        t.begin_segment(1, 2.0);
        for _ in 0..125 {
            t.accept(1, &[0.0; 320]); // 2.5 s at 16 kHz in 20 ms chunks
        }
        t.end_segment(1, 4.5);
        let ev = t.poll();
        assert_eq!(ev.iter().filter(|e| matches!(e, TranscriptEvent::Partial { .. })).count(), 2);
        assert_eq!(ev.last(), Some(&TranscriptEvent::Final { id: 1, text: "<speech 2.50 s>".into(), start_s: 2.0, end_s: 4.5 }));
        assert!(t.poll().is_empty());
    }
}
