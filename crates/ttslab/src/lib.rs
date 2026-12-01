//! Dev-only prototype of client-side NPC voice cloning (docs/research/client-side-tts.md,
//! "Prototype results"). Two binaries: `openhl-tts-test` (synthesis + benchmark) and
//! `openhl-tts-eval` (objective quality check of its output). Not wired into gameplay.

pub mod procstat;
pub mod qwen2;
pub mod voice;
