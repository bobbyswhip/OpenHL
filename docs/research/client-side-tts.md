# Client-side NPC voice: TTS, cloning, and response-text options (2025-2026)

Research date: 2026-10-01. Scope: on-device (player's own machine), in-process, cross-platform (Windows/Linux/macOS), streaming, near-real-time text-to-speech with lightweight voice cloning for OpenHL-rs NPCs, under a hard "no backend hosting" rule (every model file ships inside the client install) and a "no user-installed runtime" rule (no Python, no system ONNX Runtime/CUDA, no OS speech APIs). Full source notes with inline citations live in `research_notes/Client side NPC voice TTS options/` at the repo root; this document is the synthesized reference.

**Sections 1–11 are the original desk research; Section 12 ("Prototype results", 2026-10-01) replaces its open CPU-latency questions with measurements on this PC.** For sections 1–11, no code was written or run. Every CPU-speed number that conflicts with another source, or that has no primary citation at all, is flagged explicitly rather than smoothed over — several load-bearing numbers (Pocket TTS's own latency claim, most of all) contradict each other and need an in-house benchmark before anything is locked in.

---

## 1. The core tension, in one paragraph

Two different requirements point at two different, non-overlapping sets of models. The **size budget** (ship weights inside the client, flag anything over ~150MB) is only met by small, sherpa-onnx-native, fixed-voice models — KittenTTS (~23MB), Piper (~22-63MB/voice), Kokoro-82M (~84-88MB), Matcha-TTS (~123MB), ZipVoice (~130MB) — and **none of these do real zero-shot cloning from an arbitrary reference clip**. The **cloning requirement** (clone an NPC's voice from a few seconds of its own in-game dialogue, on CPU, with no per-voice training) is only met by Kyutai Pocket TTS, NeuTTS Air, Chatterbox, and (with caveats) XTTS-v2/F5-TTS — and **every one of these blows the 150MB budget**, several by 10-25x once their vocoder/codec component is counted honestly (NeuTTS Air's real footprint is 1.6-4GB, not the ~0.75GB often quoted; Chatterbox-Nano is ~1.94GB despite "Nano" branding). Of the cloning-capable group, **Kyutai Pocket TTS is the only one that lands anywhere near the size line** (~225-240MB) and has a workable license and a real Rust story. Two of the cloning candidates (F5-TTS, XTTS-v2) are excluded outright on license grounds regardless of size. The practical resolution recommended in Section 8 is to accept Pocket TTS's ~230MB (plus noisy-clip cleanup tooling, which adds more) as the cost of the cloning capability, rather than chasing a smaller model that can't clone.

---

## 2. Legal and ethical note (read before building the HL-extraction path)

This section is short, factual, and sourced — not legal advice. It is placed early because it bears directly on the architecture in Section 9.

**The owner's current decision**: clone each NPC's voice from its own lines in the player's Hogwarts Legacy install, as a **private, non-distributed technical demo**, with original bundled voices (not modeled on any real actor) as the intended replacement before any public release. The architecture in Section 9 is built so that swap is a config change, not a rewrite.

**What the law says, as of 2026-10-01:**
- A performer's distinctive, recognizable voice is protected in California by statutory right of publicity (Civil Code §3344, amended by **SB 683** on 2025-10-10 to explicitly cover "digital replicas," with injunctive relief available within two business days) and by common-law precedent (**Midler v. Ford Motor Co.**, 849 F.2d 460 (9th Cir. 1988)), which held that deliberately imitating a "distinctive and widely known" voice is actionable even with no actual recording used. Both tests are keyed to **commercial/advertising use** — neither directly addresses a private, non-distributed demo, which this research found no source resolving either way.
- The federal **NO FAKES Act** (S.4591 / H.R.8915), which would create a national right of publicity for AI "digital replicas," had advanced out of Senate Judiciary Committee (2026-06-22) but **had not passed** as of this writing.
- **SAG-AFTRA's 2025 Interactive Media Agreement** (ratified 95%, July 2025, ending an 11-month video-game-performer strike fought largely over this issue) requires informed written consent before a signatory studio creates or uses a performer's "Digital Replica," with a 7.5x-scale minimum for real-time AI voice generation in a game. This binds signatory studios and participating performers in an employment relationship; it does not itself create a claim against a non-signatory hobbyist, but it is the clearest industry signal of where consent norms are heading.
- A researcher **directly fetched and read** Hogwarts Legacy's Steam EULA: it states a purchaser "may not... copy, translate, reverse engineer, derive source code from, modify, disassemble, decompile, or create derivative works based on the Game Client or any portion thereof," with no carve-out for private, personal, or non-distributed use. This is a **separate, independent restriction** from the performer's-rights question above — it applies to extracting the audio files at all, regardless of whose voice is in them, and regardless of whether the resulting clone is ever distributed.
- **Real-world precedent**: Hogwarts Legacy already has multiple public Nexus Mods releases using AI-cloned voices of its own characters (*Sonorus*, *Conversational AI NPCs*, a *New Voices* soundpack reassigning 92+98 lines to cloned Hermione/Ginny/Luna/Ron/Draco voices), and the earlier, more extensively documented Skyrim precedent (via the tool xVASynth) produced public backlash from named voice actors over non-consensual cloning, particularly for explicit content. **No confirmed lawsuit or formal cease-and-desist was found for any of these**, in Hogwarts Legacy or Skyrim — the documented consequence to date is reputational/platform controversy, not adjudicated legal action.
- **The contrast that matters for this project**: every right-of-publicity and SAG-AFTRA mechanism above is triggered specifically by the voice being an **identifiable real person's**. An original voice (hired/licensed, or fully synthetic and not modeled on any real individual) sidesteps all of them simultaneously. The EULA extraction restriction, by contrast, applies equally to either case if the pipeline touches the game's shipped files at all — it is not a performer-identity question. This is why Section 9's architecture treats the voice **source** (HL extraction vs. a bundled original file) as swappable, while the downstream TTS/embedding pipeline stays identical either way.

## 3. Master comparison — cloning-capable candidates

These are the models evaluated specifically against the "zero-shot clone an NPC from a few seconds of its own dialogue, on CPU, no per-voice training" requirement.

| Model | License (redistributable in a bundled client?) | Practical disk footprint | CPU RTF / time-to-first-audio | Cloning input | Noisy-clip (music/reverb/SFX) robustness | Rust path |
|---|---|---|---|---|---|---|
| **Kyutai Pocket TTS** | MIT code / **CC-BY-4.0** weights, HF-gated with a non-removable "no non-consensual cloning" policy — bundle the weights yourself, respect the policy | **~225-240MB** (219MB base + a few 3.7-8.3MB voice embeddings) — over 150MB, but closest of the cloning group | **Contradicted**: vendor claims ~200ms TTFA / 6x realtime on Apple M4; independent Ryzen 7 5700X benchmark measured **1,713ms** TTFA — an ~8x unexplained gap, not reconciled by any source | Zero-shot from a plain WAV/MP3, ~5-15s (9s reported working); embedding exports to safetensors, 15-650KB, confirmed cacheable | No robustness data found either way; README asks for "minimal background noise, reverb, or music" | **Only official, first-party Rust path in the set**: sherpa-onnx (static-linked by default). Also a pure-Rust Candle port and an ONNX export |
| **NeuTTS Air** | HF tag says Apache-2.0, but the actual repo **LICENSE file is a different license capping commercial use at $5M/yr revenue** — unresolved conflict, get written confirmation before shipping | **~1.6-4GB** (Q4_0 GGUF backbone 502MB + required NeuCodec vocoder 1.08-2.35GB + ~39MB tokenizer) — **10-25x over budget**; a commonly-quoted "~0.75GB" figure does not survive contact with the actual file listing | Conflicting community reports: 1.1-3x realtime (Apple Silicon, GGUF) to **14.66x slower** than realtime (vanilla PyTorch); **no x86 desktop number found** | Zero-shot, 3-15s clip **plus its transcript**; `.pt` conditioning file cacheable (exact size not found) | No robustness data found; vendor duration-vs-similarity curve only (not noise-specific) | `neutts-rs` crate (MIT) exists but still calls Python to encode a new voice; static linking plausible but rests on an unverified assumption about its specific llama.cpp binding |
| **Chatterbox / Chatterbox-Nano** | MIT / MIT, clean, no caveats | Nano: **~1.94GB** practical minimum (870MB T3 backbone + 1.06GB S3Gen-meanflow vocoder + 5.7MB speaker encoder) despite "Nano"/110M-parameter branding — the vocoder was never shrunk. Original 0.5B: ~3.2GB | No CPU benchmark for the full model (even a GPU is "2.75x slower than realtime"); Nano's "3x realtime on 8 cores" is an unverified vendor claim with no methodology | Zero-shot, 5-20s clip; `Conditionals.save()/load()` (confirmed in source) cacheable — but the reference audio is **internally truncated to 6-10 seconds**, a real risk if concatenating multiple short in-game lines | Vendor documentation states plainly that "background music, room echo or a second voice gets encoded into the embedding alongside the target voice, and the model then faithfully reproduces all of it" — explicit, undisguised risk | Community ONNX export (`onnx-community/chatterbox-ONNX`) via `ort`, full DIY orchestration required; Candle port is a stub only |
| **F5-TTS** | MIT code / **CC-BY-NC-4.0 weights** — maintainer confirmed fine-tuning does not lift the restriction | **Excluded on license grounds** before size matters (~1.35GB regardless) | No public CPU benchmark (GPU-only, RTF 0.15-0.31) | Zero-shot, 4-10s clip + transcript | **Documented failure mode**, not just degradation: a GitHub issue shows a noisy reference triggering hallucinated/leaked content and runaway output length (25+s generated from an 11s input) | DakeQQ ONNX export, no Rust wrapper. **Not viable regardless of the above — license forbids commercial redistribution** |
| **Orpheus TTS** | Apache code / Llama-3.2-derived weights (Llama Community License, "Built with Llama" attribution) — clean | ~2.36GB (Q4_K_M) to 15GB (fp32); no sub-1GB variant at any quantization | No public CPU benchmark (GPU/vLLM only) | **Not true zero-shot**: production model ships only 8 fixed voices; the pretrained model's in-context cloning is unreliable, and a usable new voice needs an offline fine-tune on ~50-300 examples | Not evaluated (disqualified on capability grounds first) | Custom llama.cpp + ONNX SNAC decoder via `ort`; no native GGUF support. **Fails the "no per-voice training" requirement outright** |
| **Coqui XTTS-v2** | MPL-2.0 toolkit / **CPML (non-commercial) weights** — no commercial license available since Coqui shut down | **Excluded on license grounds** (1.87GB, ~4.5-5GB RAM regardless) | One report: ~2.05x slower than realtime (CPU unspecified) | Zero-shot, ~6-9s clip; the only model with **explicit documented support for combining multiple reference clips with "no runtime penalty"** | Community guidance: "background noise gets faithfully cloned... inherits a faint noise floor even after preprocessing" | Community ONNX export (itself CC-BY-NC), no Rust wrapper. **Not viable — license forbids commercial redistribution** |

## 4. Master comparison — small, fixed-voice, size-budget-compliant candidates

These fit the 150MB bundle budget but — with one caveated exception — cannot clone a voice at all.

| Model | License | Disk size | CPU RTF | Cloning | Notes |
|---|---|---|---|---|---|
| **KittenTTS (nano)** | Apache-2.0, clean | **~22.7MB** | ~5x realtime (i9-14900HX); one GitHub comparison called it "SLOW" relative to Piper | **None** — 8 fixed voices | Mixed quality reviews; maintainers call it an early, still-training release |
| **Piper (one medium voice)** | MIT code (archived) / GPL-3.0 successor codebase; **voice weights per-voice-licensed**, must check each | ~22-63MB | **Fastest of every candidate researched**: RTF ~0.1-0.2 (5-10x realtime) | **None** — new voices require offline GPU fine-tuning (PyTorch Lightning), not runtime cloning | `thewh1teagle/piper-rs` is an independent MIT Rust reimplementation, sidestepping the GPL-3.0 codebase entirely |
| **Kokoro-82M (q8f16 ONNX)** | Apache-2.0, clean | ~84-88MB with a few voices | ~1.3-4.6x realtime depending on hardware; ~8-9x slower than Piper in one head-to-head benchmark | **None officially** ("probably no voice cloning on the horizon" — maintainer); unofficial third-party add-on (KokoClone) bolts on unvetted zero-shot cloning | Richest community Rust ecosystem of the small models (`kokoroxide`, `kokoro-onnx`, `kokorox`) |
| **Matcha-TTS (sherpa-onnx English checkpoint)** | **Ambiguous — the specific checkpoint sherpa-onnx ships has no license field at all** (code is MIT, but that doesn't cover this checkpoint) | ~123MB (71MB acoustic + 51MB vocoder) | No desktop CPU number published anywhere (only an embedded Raspberry Pi 4 table) | **None** — single fixed speaker | Do not bundle without written clarification from the checkpoint's maintainers |
| **ZipVoice (int8 ONNX)** | **Ambiguous — open, unanswered GitHub issue** on checkpoint licensing; training data leans CC-BY-NC | ~130.2MB | No public CPU benchmark found | **Yes, zero-shot** — the only sub-150MB model that actually clones | Same licensing caveat as Matcha-TTS; this is the one candidate that could resolve the size-vs-cloning tension if the license question is answered favorably |

## 5. Other TTS evaluated and not recommended

- **OpenVoice** (MyShell AI) — MIT per GitHub (a conflicting CC-BY-NC-SA-4.0 tag on the arXiv listing page should be checked against the actual LICENSE file before relying on MIT). It is a **tone-colour converter**, not a standalone TTS — it must be layered on a separate base TTS (commonly MeloTTS), roughly doubling pipeline complexity. No official CPU benchmark exists; third-party "3-5x realtime on CPU" claims are unverified. No official Rust/ONNX path.
- **StyleTTS2** — MIT base repo (one popular redistribution layers non-commercial ethical-use conditions on top; verify the base LICENSE directly). 148M params, zero-shot from a 2-8s clip, but no official CPU RTF number exists anywhere (the architecture is widely understood as GPU/diffusion-oriented), and no official ONNX export or Rust port exists — only unofficial community ports.
- **Fish Speech / Fish Audio** — CC-BY-NC-SA-4.0 and/or a proprietary "Fish Audio Research License" that explicitly bars commercial/revenue-generating use without a paid agreement, plus a 12GB+ VRAM GPU orientation. **Excluded on license and hardware grounds.**
- **Parler-TTS** — genuinely Apache-2.0 and fully open (0.3B/0.9B/2.2B), but it is **text-prompted style control, not reference-clip cloning** — the wrong capability for this project. Official guidance explicitly discourages CPU-only use ("can require a considerable amount of time").
- **MeloTTS** — MIT, clean license, but no cloning capability, no verified primary-source CPU benchmark, and the weakest Rust fit of any candidate (no dedicated crate; would need a third-party ONNX export wired manually through `ort`).

## 6. Primary recommendation: Kyutai Pocket TTS via sherpa-onnx

Among the four genuine cloning candidates, **Pocket TTS is the clear technical leader**, despite an unresolved CPU-latency contradiction that must be benchmarked in-house before committing:

- **License is workable**: MIT code, CC-BY-4.0 weights distributed through a gated HuggingFace repo with a non-removable "no non-consensual cloning" usage policy. This is a policy to respect — consistent with the owner's own stated private-demo-only intent — not a change to the open license's redistribution terms. Practically: bundle the weights in the client install rather than calling the gated HF endpoint at runtime.
- **Smallest cloning-capable footprint by a wide margin**: ~225-240MB vs. 1.6GB+ for every other cloning candidate.
- **Cloning is native and zero-shot**: `get_state_for_audio_prompt()` takes a plain WAV/MP3 directly; one Hacker News report found a 9-second clip "captured the speaker pretty well." The resulting voice state exports to safetensors via `export-voice` — the built-in voice catalog's own cached embeddings run 15KB-650KB each, confirming compute-once-cache-forever is a first-class, documented feature, not something to build from scratch.
- **The one open risk — CPU latency — is a genuine, unresolved contradiction**: Kyutai's own README claims ~200ms to first audio and ~6x realtime on an Apple M4; an independent benchmark on an AMD Ryzen 7 5700X (a directly comparable mid-range x86 desktop) measured **1,713ms** to first audio and characterized Pocket TTS as suited to applications "where sub-second latency is not required." Neither source explains the ~8x gap. **Treat 1.7 seconds, not 200ms, as the planning assumption until an in-house benchmark on real target hardware proves otherwise.**
- **Streaming exists but only cleanly through a fork**: the official `generate_audio()` returns a full buffer, not an iterator; a community fork (`pocket-tts-timestamped`) adds a real streaming generator plus word-level (not phoneme-level) timestamps, validated against an independent ASR aligner at 44-110ms mean error — adequate for coarse viseme-switching, not fine phoneme-accurate lip-sync, and resting on a single-maintainer project rather than an official release.
- **It has the only official, first-party Rust path in the entire candidate set**: sherpa-onnx explicitly lists "Voice cloning with Pocket TTS (English)" as a supported feature, ships an official Rust crate (`sherpa-onnx` on crates.io, RAII-wrapped C API), and — critically for the no-user-installed-runtime rule — **defaults to static linking** ("The default Rust setup uses static linking," per its own setup guide), backed by a CMake build (`BUILD_SHARED_LIBS OFF` by default) that fetches static `.a`/`.lib` ONNX Runtime archives rather than shared libraries whenever GPU support isn't requested. A pure-Rust Candle port (`babybirdprd/pocket-tts`) and a Rust/XN port by a known Candle author exist as backups if the sherpa-onnx C++ dependency is ever unwanted — though neither has an independent benchmark confirming parity with the official implementation.

NeuTTS Air and Chatterbox-Nano remain fallback candidates worth prototyping if Pocket TTS's real-world CPU latency proves unacceptable, but both carry meaningfully worse size (1.6-4GB and ~1.94GB respectively), and NeuTTS Air additionally carries the unresolved $5M-revenue-cap license conflict. **Pocket TTS should be the default engineering target, not a tentative one.**

## 7. Cloning from noisy Wwise clips: what works, what's unverified

Every cloning model's own documentation gives the same warning, and **none has been benchmarked against the Wwise-extracted, music-and-reverb-laden clips this project would actually use**: the embedding faithfully reproduces whatever is in the reference clip, it does not filter it out. F5-TTS has the worst documented outcome — a GitHub issue shows a noisy reference triggering hallucinated/leaked audio and runaway output length — but F5-TTS is already excluded on license grounds. No source for Pocket TTS, NeuTTS Air, Chatterbox, or XTTS-v2 reports a specific test against a clip containing background **music** (as opposed to generic room noise) and states the concrete result; every citation found is vendor guidance to avoid it, not a case report of someone doing it.

**Preprocessing tooling, CPU- and Rust-feasible:**
- **Music/SFX separation**: Demucs, specifically an ONNX export (`htdemucs-onnx`) that runs on plain `onnxruntime` with **no PyTorch dependency**, in two sizes (316MB fp32 / 166MB fp16), processing a 7.8-second segment in **~1.6 seconds on an Apple M4 Pro CPU** (RTF ≈ 0.20, ~1.1GB RAM) — comfortably fast enough as a one-time, per-NPC preprocessing step, and consumable from Rust via the same `ort` crate already in play for ONNX-based TTS paths. This adds a further 166-316MB to the client bundle if shipped — a real, compounding cost on top of Pocket TTS's own ~230MB that should be weighed honestly against the 150MB target, which this whole pipeline already exceeds.
- **Noise suppression**: DeepFilterNet has a genuine, production Rust core (`deep_filter` crate, MIT, RTF ~0.19 single-threaded on an Intel i5-8250U) — but its documented, shipped capability is **noise suppression, not dereverberation**. Academic work treats dereverberation as a research extension on top of it, not a built-in feature.
- **Dereverberation**: no equivalent "Demucs for reverb" tool was found. The classical algorithm (WPE) is signal-processing math, not a trained network, but only a Python reference implementation (`nara_wpe`) exists, with no Rust port. **Reverb will likely remain baked into the cloned voice regardless** — this residual risk should be communicated plainly, not assumed solved.

**Embedding caching is a first-class, documented feature for the models that matter**: Pocket TTS (`export-voice` → safetensors, 15-650KB, confirmed), NeuTTS Air (`encode_reference` → `.pt`, size unconfirmed), and Chatterbox (`Conditionals.save()/load()`, confirmed directly from source code) all cleanly separate "compute conditioning from reference audio" from "generate speech." This means the expensive cleanup pass (source separation + noise suppression) only needs to run **once per NPC voice**, never per line of dialogue generated — a meaningful cost amortization that makes the preprocessing budget above tolerable even though it isn't free.

**One real risk for the concatenation idea** ("combine 2-3 short Wwise lines to get more reference audio"): Chatterbox's source code **internally truncates reference audio to 6-10 seconds**, so concatenating three ~3-4s lines risks silently discarding the tail. Only XTTS-v2 (already excluded on license grounds) has an explicit, documented "multiple references, no runtime penalty" statement; for Pocket TTS and NeuTTS Air the evidence is about total *duration* helping, not *multiplicity* specifically, and no source tests the specific scenario of concatenating differently-noisy clips.

## 8. Phoneme timing / viseme lip-sync

**No TTS engine surveyed exposes production-ready phoneme-level timing through a public, Rust-reachable API.** Internal duration prediction is architecturally universal in VITS/FastSpeech-style non-autoregressive models (Piper, Kokoro, Matcha-TTS) — it's literally how they regulate output length — but almost none of the popular CPU-friendly runtimes surface it: mainline Piper has none (a fork, Piper Plus, adds JSON/TSV/SRT phoneme timing); Kokoro's Python package has native per-token timing, but the cross-platform ONNX/Rust path drops it entirely; sherpa-onnx has an **open, unshipped feature request** for word timestamps. F5-TTS structurally has no duration predictor at all (already excluded on license grounds regardless). Pocket TTS is the best case in the cloning group: the official release has no timing, but the community fork `pocket-tts-timestamped` adds word-level (not phoneme-level) timestamps validated at 44-110ms mean error against an independent aligner.

**Fallback: Rhubarb Lip Sync** — MIT-licensed, fully offline, cross-platform (Windows/macOS/Linux), and genuinely **TTS-engine-agnostic** since it works directly from the audio waveform (plus optional known dialogue text for better accuracy) rather than needing model-specific integration. It outputs viseme-class timings directly (A-X mouth shapes, TSV/XML/JSON), skipping the separate phoneme-to-viseme mapping step that a raw forced aligner (MFA, Gentle, wav2vec2-CTC) would require. No native Rust binding exists — integration today means shelling out to the Rhubarb CLI binary as a subprocess — and no quantified CPU benchmark was found, though it multithreads across all available cores by default.

Standard viseme sets for mapping a phoneme/word timing array to mouth shapes: **Preston Blair** (9-10 shapes, sources disagree on the exact count; the classic hand-drawn animator standard) and **Meta/Oculus OVRLipSync** (15 targets: sil, PP, FF, TH, DD, kk, CH, SS, nn, RR, aa, E, ih, oh, ou — supports both offline and real-time streaming modes).

**For real-time/streaming latency**: no source quantifies incremental, chunk-at-a-time forced alignment for any tool surveyed. The one confirmed low-latency, streaming-native precedent is Kyutai's own delayed-streams architecture (80ms alignment granularity on the ASR side, by design — not a bolt-on). The practically safe design, absent a benchmarked alternative, is to treat alignment as a **short pre-roll pass per dialogue line** (synthesize/align before or concurrently with starting playback) rather than assuming true per-chunk incremental alignment is available from any surveyed tool — dialogue lines are short, so even a non-trivial alignment pass should complete within a human-perceptible pre-speech buffer, but this sizing judgment is a reasoned inference, not a benchmarked claim, and should be measured directly.

## 9. Recommended architecture

### 9.1 Swappable voice-source pipeline

Build the per-NPC voice pipeline around a `VoiceSource` abstraction with two interchangeable backends feeding the **same** downstream embedding-cache and TTS-generation pipeline:

1. **`HlInstallExtraction`** (today's backend, private demo only): read the already-decoded Wwise dialogue clip for an NPC from the player's own legally-owned install → Demucs-ONNX for music/SFX separation → DeepFilterNet for residual noise suppression (reverb will likely remain, see Section 7) → feed the cleaned clip to Pocket TTS's cloning API.
2. **`BundledVoiceFile`** (the intended backend before any public release): load a pre-recorded, original voice sample shipped inside the game's own install, skip the extraction/cleanup steps entirely, feed directly to the same cloning API.

Both terminate in the same embedding-computation step, and the resulting voice embedding is cached identically regardless of source:
- Cache key: hash of the **cleaned** reference audio + the TTS model version + the preprocessing-pipeline version.
- Cache contents: the small safetensors voice-state file (15-650KB for Pocket TTS), stored in a local, per-install cache directory.
- No network round-trip anywhere in this flow — it is entirely local, by construction satisfying the no-backend-hosting rule.
- Cache invalidation: automatic whenever the key's inputs change (model update, pipeline update, or a different/updated reference clip).

Built this way, **removing the HL-cloning path before any public release is a one-line backend swap and a config flag, not a pipeline rewrite** — the architectural insurance the legal section above calls for.

### 9.2 CPU and thread budget

Run all inference (TTS, and the preprocessing pass) on dedicated background thread(s), separate from the main ~11ms/frame game thread, using each runtime's own thread-limiting API:
- **sherpa-onnx / `ort`**: `SessionBuilder::with_intra_threads(n)` / `with_inter_threads(n)` cap ONNX Runtime's thread pool directly (falls back to the `OMP_NUM_THREADS` env var if the underlying build uses OpenMP — verify which applies to the fetched binary).
- **candle** (if the Candle Pocket TTS port is used instead): thread count runs through `rayon`, capped via `RAYON_NUM_THREADS` or `rayon::ThreadPoolBuilder::build_global()`. **Caveat**: even `RAYON_NUM_THREADS=1` carries measurable scheduling overhead versus removing rayon entirely in at least one reported case (69.5 vs. 53.6 tok/s on a small model) — benchmark this directly rather than assuming a clean 1:1 cap.
- **If a client-side LLM is ever attempted** (see Section 10): `llama-cpp-2`'s `LlamaContextParams::with_n_threads(n)` / `with_n_threads_batch(n)` provide the same kind of chainable cap.
- **Bevy integration**: spawn background work via Bevy's task-pool pattern (the engine is mid-migration from a dedicated `AsyncComputeTaskPool` to a unified `ComputeTaskPool` + `TaskPool::spawn_blocking` — check which side of that change the project's pinned Bevy version is on) and channel the completed/streamed result back to the main ECS schedule. No source found directly validates "dedicated low-priority OS thread" vs. "Bevy task pool" vs. "separate process" specifically for ML inference in a game — this is a reasoned engineering choice, not a cited precedent, and the Bevy task-pool pattern is the lower-risk default absent one.
- **Target latency**: because Pocket TTS's own CPU latency claim is unresolved (200ms vs. 1.7s, see Section 6), design for **chunked streaming playback** (via the `pocket-tts-timestamped` fork's streaming generator) so the first short audio chunk starts playing as early as possible rather than waiting for the full utterance — this turns a possible multi-second total generation time into a sub-second-feeling perceived start. This has not been benchmarked end-to-end and should be one of the first things validated on real target hardware.

### 9.3 Static linking / no-user-installed-runtime

The sherpa-onnx/Pocket TTS path is the most concretely de-risked option found: its Rust bindings default to static linking (confirmed by reading the CMake build scripts directly — `BUILD_SHARED_LIBS OFF` by default, static `.a`/`.lib` ONNX Runtime archives fetched whenever GPU support isn't requested). The generic `ort` crate (fallback path for a raw ONNX export) was independently confirmed, by reading `ort-sys/build/main.rs` directly, to statically link ONNX Runtime by default on Linux; on Windows and macOS its prebuilt-binary table has no plain CPU-only entry, silently substituting a DirectML- or CoreML-flavored static build instead — harmless in practice (these are OS-provided frameworks, not user-installed runtimes) but worth an empirical check of the built binary's output directory before shipping. `candle`'s CPU backend is confirmed pure-Rust by default (its only required matmul dependency, `gemm`, is pure Rust; MKL/Accelerate/CUDA are all opt-in features). **No candidate in this research was found to unavoidably require a separate dynamic library the end user must install** — every path traced to either pure Rust or a C/C++ build that defaults to (or can be forced into) static linking.

### 9.4 Fallback for low-end PCs

- **First choice**: reuse a previously-cached, already-rendered audio file for a repeated line — zero CPU cost, fully local.
- **Second choice**: if a line has never been synthesized and a CPU/thread budget check fails, or generation exceeds a timeout, drop to **text-only subtitles** rather than stalling the game.
- **Last resort, explicit exception**: an optional server-side TTS assist for this hardware tier only. This knowingly breaks the project's cost-conscious, self-hosted-by-default design and should be a deliberate, separately-approved carve-out for low-end hardware specifically — not folded quietly into the default architecture.

## 10. Can NPC response text itself run client-side?

**Verdict: stay hosted or hybrid for now; this is unproven at the latencies needed, not ruled out in principle.**

The only directly-measured 1-2-thread CPU benchmark found for any candidate-class model is **Qwen2.5-Coder-3B-Instruct (Q4_K_M) on an Intel Core i7-8700** (a genuinely mid-range, if dated, desktop CPU): **5.64 tok/s at 1 thread, 9.15 tok/s at 2 threads**. At 2 threads, a 30-token NPC reply would take **~3.3 seconds** — directly missing a 1-2 second latency target for a 3B-class model, before even accounting for prompt-processing (prefill) time on a system-prompt-plus-character-context prefix, which was not benchmarked at low thread counts anywhere found.

Smaller 0.5-1.7B candidates (Qwen2.5-0.5B/1.5B-Instruct, SmolLM2, Qwen3-0.6B/1.7B, Llama-3.2-1B — all confirmed to exist and ship with GGUF quantizations) have **no directly-measured 1-2-thread benchmark at all**. The only evidence for their speed is an extrapolation from the 3B data point (roughly 2-4x faster, i.e., plausibly 15-35 tok/s at 2 threads) — reasoned, but not cited, and should not be treated as confirmed until measured directly.

Quality drops sharply in exactly the range that would be fast enough: IFEval scores roughly double moving from 1.5B to 3B in the Qwen/Llama families (Qwen2.5-1.5B: 42.5 vs. Llama-3.2-3B: 77.4), and the purpose-built NPC-dialogue fine-tunes that exist (Gigax's NPC-LLM family) deliberately target 3.8B-7B with **GPU** inference rather than the sub-2B range — suggestive that practitioners who've actually tried this haven't found smaller models sufficient even for short, structured outputs.

**The 11ms/frame constraint is not actually the binding limit** here — generation should run on a background thread exactly like TTS, with only the completed (or streamed) text touching the main loop. The real risk is total CPU core contention across render/logic/TTS/LLM threads, not a per-frame stall on any one subsystem; this depends on the game's actual minimum-spec core count, which is outside this research's scope.

**Recommended path**: prototype client-side generation at 0.5-1.7B scale with a strict timeout, for latency-insensitive flavor lines only, falling back to a small pool of pre-authored lines or a hosted/larger model otherwise. Treat response-text generation as server-assisted by default, not the committed design, while audio synthesis of whatever text is produced (local or hosted) stays entirely client-side regardless — that half of the design is not in question. The single highest-value next step here is a direct `llama-bench -t 1 -t 2` run of Qwen2.5-0.5B/1.5B-Instruct on representative hardware, rather than further extrapolation.

## 11. What to verify before committing (open items)

- **Pocket TTS's real CPU latency on target hardware** — the 200ms-vs-1,713ms contradiction is the single most consequential unresolved number in this whole research pass.
- **Whether sherpa-onnx's official Rust bindings cover streaming TTS specifically** (vs. batch-only) — not confirmed from documentation; the bindings are a recent (mid-2026) replacement for a deprecated community crate.
- **Whether the Candle Pocket TTS port (`babybirdprd/pocket-tts`) stays free of `mkl`/`accelerate`/`cuda` features** in its own manifest, if it's used as the pure-Rust fallback to sherpa-onnx.
- **Whether reverb specifically survives the Demucs+DeepFilterNet cleanup chain** on an actual noisy Wwise clip — no tool surveyed confirms dereverberation, only noise/music suppression.
- **Direct `llama-bench` numbers for the small-LLM candidates at 1-2 threads**, since the entire client-side-text-generation verdict currently rests on extrapolation from a single 3B data point.
- **Written license clarification from k2-fsa** before bundling Matcha-TTS's specific sherpa-onnx checkpoint or ZipVoice — both currently ship with no resolvable license grant for their weights.

---

## 12. Prototype results (2026-10-01, measured on this PC)

**Verdict:**
- **Pocket TTS is good enough and fast enough for NPC voices on one CPU thread.** The 200 ms vs 1.7 s contradiction in §6 resolves to "both, depending on load". On an idle machine: ~0.74 s to first audio, RTF 0.31. Under heavy CPU contention: 1.2–1.7 s.
- **A fully client-side conversation turn is playable at 2 threads with the 1.5B model.** Speech → reply → cloned voice, all on the CPU and in-process: ~2.1 s mean / 3.5 s worst from the end of the player's speech to the first NPC audio.
- **Recommended:** Qwen2.5-1.5B-Instruct Q4_K_M, 2 threads, below-normal priority, plus the two latency fixes below (AVX2 kernels, per-NPC prompt prefill).
- **Not measured: frame-time impact while the game runs.** The GPU went into a lost state during this session (`nvidia-smi`: "GPU is lost. Reboot the system to recover this GPU"), and `openhl level --world` died at startup with `DeviceLost`. Every number here is **standalone**. See "Not measured" below.

### Setup
- **Machine:** i7-14700K (20 cores / 28 threads), 64 GB, Windows 11.
- **Code:** crate `crates/ttslab` (dev-only, not wired into gameplay), three binaries:
  - `openhl-tts-test`: clone 3 NPCs, synthesise 5 new lines each, time everything;
  - `openhl-convo-test`: the full offline turn;
  - `openhl-tts-eval`: objective quality checks.
  - The voice input is a swappable `VoiceSource` (`voice.rs`): `InstallClips` (an HL speaker's own lines from `hlconv vo` output) or `BundledWav` (an original sample, as used for the "player" voice). Everything downstream is identical.
- **Build:** one statically linked exe (19 MB with onnxruntime inside). Its only DLL imports are Windows system DLLs + the VC++ runtime (`VCRUNTIME140`/`api-ms-win-crt-*`), the same as the game; no onnxruntime/ORT DLL. sherpa-onnx's build script fetches its official prebuilt **static** libs from GitHub at build time.
- **Priority and threads:** all runs at **below-normal process priority**. Threads are capped through each runtime's own setting: sherpa `num_threads`, and candle's `RAYON_NUM_THREADS`/`CANDLE_NUM_THREADS`, checked at startup.
- **Machine load:** other agents shared the machine. Every run records the other processes' CPU load. The numbers below come from **quiet** runs (others ≤ 3 busy logical CPUs); the contended runs are summarised at the end.
- **NPCs and references:** Eleazar Fig (professor), `t3studentravenclawfemale1` (student) and `t3townspersonmale1` (Hogsmeade villager; exported for this test with `hlconv vo --speakers t3townspersonmale1,... --out <scratch>`).
  - Each reference is the cleanest 1–2 of that speaker's confident-match 2–8 s lines: ranked by speech-to-floor SNR, trimmed, joined with 250 ms gaps, ≤ 10 s, RMS-normalised, 48→24 kHz.
  - HL VO is dry studio dialogue (42–73 dB SNR), so the music/reverb cleanup chain in §7 was **not needed** for these clips.

### Samples (listen here)
- `%LOCALAPPDATA%\OpenHL\scratch\tts\`: `fig_ref.wav`, `student_ref.wav`, `villager_ref.wav` (the reference used) and `<npc>_1..5.wav` (new in-character lines). `README.txt` lists every line.
- `%LOCALAPPDATA%\OpenHL\scratch\tts\convo\`: `<npc>_<n>_question.wav` → `<npc>_<n>_npc_reply_{0.5b,1.5b,3b}.wav`, with `README.txt` (question, what the ASR heard, the reply).

### TTS alone (Pocket TTS int8 via sherpa-onnx 1.13.8, 15 lines of 2.9–5.5 s)

| Threads | Time to first audio (mean / min–max) | RTF (wall / audio) | CPU-s per audio-s | CPU while generating | Peak RAM (working set) |
|---|---|---|---|---|---|
| **1** | **742 ms** / 480–1078 | **0.31** | **0.30** | 99 % of one core | 594 MB |
| 2 | 759 ms / 441–1268 | 0.30 | 1.07 | 361 % of one core | 586 MB |
| 4 | 767 ms / 436–1151 | 0.29 | 2.58 | 880 % of one core | 587 MB |

**Model on disk:** 189 MB. That is `lm_main.int8` 76 + `encoder` 73 (fp32, only used for cloning) + `decoder.int8` 23 + `text_conditioner` 16 + `lm_flow.int8` 10, plus 0.2 MB of tokenizer JSON. The download is a 98 MB `.tar.bz2`; the weights are CC-BY-4.0 (the `LICENSE` in the archive).

**Load time:** 0.5 s; 305 MB working set after load.

**Extra threads buy nothing.** onnxruntime's worker threads spin: 2 threads burn 3.5× the CPU for the same speed, and 4 threads burn 8.6×. **Use 1 thread for TTS.**

**Time to first audio is per sentence, not per chunk.** sherpa's Pocket TTS runs the whole autoregressive latent loop for a sentence before the Mimi decoder emits anything, so the first audio arrives at ~70 % of the sentence's synthesis time. Feeding it short sentences (or clauses) is the latency lever.

**Speaker embedding:** **62–94 ms CPU** per 6–9 s reference, at 1 thread. This is measured directly as the median of 6 synthesis calls with the embedding cache off, minus 6 with it on.
- sherpa keeps an in-process LRU of embeddings keyed by the reference audio's hash, and its C API does not expose the embedding tensor.
- So the prototype's persistent cache is the prepared 24 kHz reference clip (≈ 0.3–0.4 MB per NPC, keyed by sample hash + model id). Recomputing the embedding costs < 0.1 s once per NPC per session.

### Quality

Measured with `openhl-tts-eval`:
- WeSpeaker ResNet34 speaker embeddings (cosine similarity to each NPC's reference);
- Parakeet-TDT 0.6B as an independent listener.

Both are evaluation-only, not for shipping.

| NPC | Generated → own reference | Generated → other NPCs' references | Real held-out HL lines → own reference (ceiling) | Word error rate |
|---|---|---|---|---|
| Fig (professor) | 0.56 | 0.60 | 0.76 | 3 % |
| Student | 0.69 | 0.51 | 0.86 | 0 % |
| Villager | 0.75 | 0.53 | 0.87 | 8 % |

**Intelligibility is excellent:** 3.6 % WER overall (7 of 193 words; e.g. "runes" heard as "runs", "Mind yourself" as "Mend yourself").

**The student and villager clones clearly sound like themselves.** They are much closer to their own reference than to the other NPCs' references, though below what the real recordings score.

**Fig is the weak clone.** His generated lines are no closer to his own reference than to the others, and even his real lines separate poorly (0.76 vs 0.70). The likely cause is his low, breathy, mid-range delivery, plus a reference whose first line (`eleazarfig_11543`) is itself only a duration-matched guess (M4c). Picking his reference by ear, or from more lines, is the first thing to try.

**Overall:** good for a tech demo; not indistinguishable from the actors. Listen to the samples before deciding.

### Lip-sync timings
- **sherpa's Pocket TTS returns no phoneme or word timings** (and neither does its C API).
- **Cheapest alternative, measured:** run the **streaming Zipformer we already ship for speech-to-text** over the generated audio. It needs no extra package bytes and costs 0.19 CPU-s per audio-s at 1 thread, i.e. under 1 s of one core per typical line.
- Its word starts trail Parakeet's by a near-constant **360 ms** (the model's streaming emission delay). After subtracting that constant, the error is **65 ms mean / 120 ms p90** over 174 matched words. That matches the `pocket-tts-timestamped` fork's 44–110 ms (§6) and is enough for word-level viseme switching.
- Because we know the text, recognition errors don't matter: align the recognised words to the known script.
- For phoneme-level shapes: words → phonemes via a pronunciation lexicon, spread over each word's span. Rhubarb (an external process) and the M9 level→jaw hook remain fallbacks.

### Full offline conversation turn

Pipeline:
1. A player question WAV (never the mic) is streamed at real time in 100 ms chunks into the **streaming Zipformer** (sherpa-onnx `streaming-zipformer-en-2023-06-26`, int8).
2. **Qwen2.5-Instruct Q4_K_M** (official Qwen GGUFs) runs via candle 0.11. The system prompt holds the NPC's name, role and location, plus "1–2 short sentences". Sampling is at temperature 0.7 / top-p 0.9 with a fixed seed. Generation is capped at 2 sentences / 80 tokens.
3. Each finished sentence goes straight to a TTS worker thread (Pocket TTS clone of that NPC) while the LLM keeps generating.

Latency is measured from the end of the player's speech to the first NPC audio sample. The table shows means over 6 turns (3 NPCs × 2 questions), quiet machine, below-normal priority.

| Model | Threads (LLM = ASR = TTS) | End-to-end first audio, mean / max | ASR final + reply prefill + first sentence + TTS first audio | Decode tok/s | CPU while busy | Peak RAM |
|---|---|---|---|---|---|---|
| 0.5B | 1 | 4.07 s / 7.70 s* | 0.04 + 1.16 + 1.25 + 1.63 s | 10.8 | 80 % of one core | 1.67 GB |
| 0.5B | 2 | 1.99 s / 3.56 s | 0.03 + 0.49 + 0.45 + 1.02 s | 23.3 | 311 % | 1.67 GB |
| 0.5B | 4 | 1.73 s / 2.84 s | 0.03 + 0.38 + 0.32 + 1.01 s | 28.9 | 809 % | 1.67 GB |
| 1.5B | 1 | 2.67 s / 4.22 s | 0.03 + 0.67 + 0.81 + 1.16 s | 14.6 | 70 % | 2.61 GB |
| **1.5B** | **2** | **2.11 s / 3.48 s** | 0.02 + 0.41 + 0.56 + 1.11 s | **21.2** | 299 % | **2.61 GB** |
| 1.5B | 4 | 1.97 s / 2.97 s | 0.02 + 0.40 + 0.47 + 1.08 s | 23.5 | 779 % | 2.61 GB |
| 3B | 1 | 4.16 s / 5.63 s | 0.03 + 1.38 + 1.74 + 1.02 s | 8.3 | 73 % | 3.81 GB |
| 3B | 2 | 3.02 s / 4.00 s | 0.02 + 0.82 + 1.16 + 1.02 s | 12.1 | 285 % | 3.81 GB |
| 3B | 4 | 2.78 s / 3.52 s | 0.02 + 0.65 + 0.98 + 1.12 s | 13.6 | 729 % | 3.81 GB |

\* The 0.5B 1-thread run had ~10 busy CPUs from other processes (not quiet); treat it as pessimistic. 1.5B at 2 threads and **normal** priority gave 2.23 s mean / 20.0 tok/s, so below-normal priority costs nothing when the machine isn't saturated.

**Disk per package:**
- ASR: 69 MB (int8 encoder/decoder/joiner + tokens).
- LLM: 475 / 1,072 / 2,014 MB (Q4_K_M GGUF) + a 7 MB `tokenizer.json`.
- TTS: 189 MB.
- **Total for the recommended set: ~1.34 GB.**

**Load time:** all three models in 3.5–4.2 s.

**Per-NPC system-prompt prefill:** ~80 tokens, done once when the NPC comes into range and kept as a KV-cache snapshot (see fixes below). It takes 1.1–3.0 s for 1.5B and 2.1–6.1 s for 3B, depending on threads. It is off the critical path, alongside the voice embedding.

**CPU% caveat:** the 2- and 4-thread rows overlap an LLM pool and a TTS pool, and onnxruntime/candle spin-wait. Hence the 300–800 % peaks during a ~2–5 s turn; the average over a conversation is far lower. In a game build, TTS should stay at 1 thread (see the TTS-alone table) and only the LLM gets 2.

**Reply quality** (all three models' replies are in the convo README):
- **0.5B** is fluent but confused. It answers "do you think I'm ready?" with "Yes, I'm ready for the next trial", and "I've seen your textbook in the library, but I haven't seen it anywhere."
- **1.5B** is in character and coherent ("I'm afraid I haven't seen it, but I'll try to find it for you"; "check out the shop by the old oak tree"), though wordy.
- **3B** is the most flavourful ("How about some fresh honey or a wool scarf for warmth?", "use the secret passage behind the paintings") and copes best with ASR errors ("I'm not sure what 'habology' is").

**Speech-to-text:**
- The 20M zipformer (`2023-02-17`) that M9 §10 suggested **dropped the first word of 5 of 6 questions** ("Professor, what…" → "or what…") even with pre-roll, fp32 weights or beam search. It also drops it on its own test clip.
- The 2023-06-26 model (70 MB int8) gets them right. It does add a spurious first word on 3 of 6 ("the professor…", "pay have you…"), which the LLM ignores. **Use the 2023-06-26 model.**
- The end-of-speech → final-text cost is 20–50 ms, because streaming keeps up in real time (RTF 0.035–0.06).

### Two fixes that were needed (both in `crates/ttslab`, measured)
1. **Build candle with AVX2/FMA** (`-C target-cpu=x86-64-v3`). candle's quantized k-quant dot products only use SIMD when the target feature is on at compile time. The default `x86_64` target is SSE2-only, so a stock build ran the 0.5B model at 2.3 tok/s.
   - **This fix gave 3.3–3.4×** (2.3 → 7.7 tok/s under the same contention).
   - x86-64-v3 means Haswell (2013)+ / Zen 1+. For a shipped client: build that baseline, or ship two LLM backends behind runtime CPU detection.
2. **Prefill each NPC's system prompt once and keep its KV cache.** candle's CPU quantized matmul gains almost nothing from batching a prompt (~15 tok/s prefill at 1 thread, ≈ decode speed). Re-prefilling a 100-token prompt therefore cost **10 s** per reply.
   - `crates/ttslab/src/qwen2.rs` vendors candle's `quantized_qwen2` (MIT/Apache) with `kv_snapshot`/`kv_restore`.
   - Each reply now prefills only the player's ~20-token turn: 0.4–0.8 s instead of 10 s.
   - **This fix gave end-to-end 14.5 s → 4.2 s** at 1 thread under contention.

### Under contention (the "game running" proxy)

Measured, not controlled: during the first suite another agent's `openhl` world window held ~13.5 cores, plus rustc builds (others busy ≈ 15–20 of 28 logical CPUs).
- Below-normal-priority pipeline runs slowed **about 1.5–2×**: 1.5B, 2 threads went from 2.1 s → 3.8 s end-to-end and 21 → 12 tok/s.
- TTS-alone at 1 thread went from 0.74 s → 1.25 s TTFA.

This is the right direction for a game (the game wins), and it shows the turn stays in the ~4 s range when the CPU is busy. A machine with 6–8 cores, where the game itself uses most of them, will look more like these contended numbers than the quiet ones.

### Not measured
- **Frame-time impact in a running game:** the GPU was lost (driver state; needs a reboot) after another agent's world session closed, so no `openhl` window could open. What to run after a reboot, one game window, nothing else:
  1. `openhl level --world --novsync --no-overlay --autopath "0,1.7,0;0,1.7,-6" --path-speed 0.1 --look 0,15,-60` (60 s courtyard hold, prints `AUTOPATH SUMMARY`), once alone;
  2. the same command again while `openhl-convo-test --threads 2 --llm 1.5b --repeat 20` runs (`--repeat` is built for this);
  3. compare frame-time p50/p99 and `perf` main/render ms.
- **Licences for shipping** (prototype used them for a dev test only):
  - Qwen2.5-0.5B/1.5B: Apache-2.0, fine to bundle.
  - **Qwen2.5-3B: "Qwen Research License" (non-commercial), do not ship.**
  - Pocket TTS weights: CC-BY-4.0, attribution required.
  - Zipformer: Apache-2.0.
  - Parakeet and WeSpeaker were evaluation tools only.

### Recommendation / next step
1. **Recommended configuration:**
   - **Qwen2.5-1.5B-Instruct Q4_K_M** (Apache-2.0, 1.07 GB) on **2 threads**;
   - **Pocket TTS on 1 thread**;
   - **streaming Zipformer 2023-06-26 on 1 thread**;
   - all at below-normal priority;
   - voice embedding and system-prompt prefill done when an NPC comes into range;
   - TTS started on the first finished sentence.

   Expect ~2 s to first NPC audio on an idle 8+-core CPU and ~4 s on a busy one. Cover it with M4c's "thinking" pose.
2. **Before wiring anything:** run the frame-time A/B above after the reboot. Then try Qwen3-1.7B (Apache-2.0; candle has `quantized_qwen3`) as a drop-in for better replies at similar cost.
3. **Latency trims still on the table:**
   - **Send the first clause to TTS** (split at the first comma once ≥ 4 words); sentence-level first audio is ~1.0 s of the 2.1 s.
   - **Stop onnxruntime spin-waiting** (would need sherpa to expose `session.intra_op.allow_spinning`).
   - **Keep candle's token embedding quantized:** it is dequantized to f32 at load, ≈ 0.9 GB of the 1.5B's 2.6 GB working set.
