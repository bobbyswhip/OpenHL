//! Hardware → quality tier, and tier → knobs (docs/design/hardware-scaling.md).
//!
//! The tier is the existing render preset ([`Quality`]): Very Low (safety tier: 8 GB RAM,
//! integrated GPUs, 2-3 GB cards), Low (HL's minimum spec: GTX 960 4 GB / RX 470 4 GB, 4 cores,
//! 16 GB), Medium, High (HL's recommended spec: GTX 1080 Ti / RX 5700 XT, 6-8 cores) and Ultra.
//! [`recommend`] takes the weakest link of the GPU class, graphics memory, system memory, CPU
//! threads and the display; [`TierKnobs::for_quality`] turns a tier into every budget the client
//! scales (texture pool and sizes, upload and spawn budgets, streaming reach, local shadows,
//! dynamic lights, GI bake time, crowd caps, worker threads).

use crate::render::Quality;

/// What the detector could tell about the machine, in the units the rules use.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Specs {
    /// Adapter name as the driver reports it ("NVIDIA GeForce GTX 960").
    pub gpu_name: String,
    pub gpu_kind: GpuKind,
    /// Device-local graphics memory, when the backend tells us (Vulkan heaps; else estimated).
    pub vram_mib: Option<f32>,
    pub ram_mib: f32,
    /// Available RAM at launch (what other programs leave the game), when known.
    pub ram_free_mib: Option<f32>,
    /// Logical CPUs.
    pub threads: usize,
    /// Primary display (width, height) in physical pixels.
    pub display: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuKind {
    Discrete,
    Integrated,
    /// Software / virtual / unknown adapters.
    Other,
    #[default]
    Unknown,
}

/// The recommendation and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Recommendation {
    pub tier: Quality,
    /// One line per component: "graphics memory 4.0 GB: Low".
    pub reasons: Vec<String>,
}

const GIB: f32 = 1024.0;

/// Weakest-link mapping: each component gives the highest tier it supports; the display can take
/// one step off; the result is the minimum.
pub fn recommend(s: &Specs) -> Recommendation {
    let mut reasons = Vec::new();
    let mut tier = Quality::Ultra;
    let mut cap = |q: Quality, why: String, reasons: &mut Vec<String>| {
        reasons.push(format!("{why}: {}", tier_label(q)));
        if q < tier {
            tier = q;
        }
    };

    // GPU class by name (a cap; the memory rule below does the rest). Unknown discrete cards
    // are capped at High: Ultra only for recognised classes.
    let class = gpu_class(&s.gpu_name);
    match s.gpu_kind {
        GpuKind::Integrated => cap(Quality::VeryLow, format!("integrated graphics ({})", name_or(&s.gpu_name)), &mut reasons),
        GpuKind::Other => cap(Quality::VeryLow, format!("no hardware graphics adapter ({})", name_or(&s.gpu_name)), &mut reasons),
        GpuKind::Discrete | GpuKind::Unknown => match class {
            Some(c) => cap(c, format!("graphics card {}", name_or(&s.gpu_name)), &mut reasons),
            None => cap(Quality::High, format!("graphics card {} (not recognised)", name_or(&s.gpu_name)), &mut reasons),
        },
    }

    // Graphics memory: HL needs 4 GB; Ultra's 4096² cascades, 512 env maps and a 4.5 GB texture
    // pool want 10 GB or more.
    match s.vram_mib {
        Some(v) => {
            let q = if v >= 10.0 * GIB - 512.0 {
                Quality::Ultra
            } else if v >= 7.5 * GIB {
                Quality::High
            } else if v >= 5.5 * GIB {
                Quality::Medium
            } else if v >= 3.5 * GIB {
                Quality::Low
            } else {
                Quality::VeryLow
            };
            cap(q, format!("graphics memory {:.1} GB", v / GIB), &mut reasons);
        }
        None => {
            let q = if s.gpu_kind == GpuKind::Discrete { Quality::Low } else { Quality::VeryLow };
            cap(q, "graphics memory unknown".to_owned(), &mut reasons);
        }
    }

    // System memory: HL's minimum is 16 GB. 8 GB machines are the safety tier (smaller streaming
    // reach, no warm tiers) and 12 GB machines are Low. What other programs leave free at launch
    // caps it too (1.0.2: a 15.3 GB laptop with 6.2 GB free was rated "15 GB: Ultra").
    let by_total = if s.ram_mib < 11.5 * GIB {
        Quality::VeryLow
    } else if s.ram_mib < 15.0 * GIB {
        Quality::Low
    } else {
        Quality::Ultra
    };
    let by_free = s.ram_free_mib.filter(|f| *f > 0.0).map_or(Quality::Ultra, |f| {
        if f < 3.0 * GIB {
            Quality::VeryLow
        } else if f < 4.5 * GIB {
            Quality::Low
        } else if f < 7.0 * GIB {
            Quality::Medium
        } else if f < 10.0 * GIB {
            Quality::High
        } else {
            Quality::Ultra
        }
    });
    let free = s.ram_free_mib.filter(|f| *f > 0.0).map_or(String::new(), |f| format!(", {:.1} GB free", f / GIB));
    cap(by_total.min(by_free), format!("system memory {:.0} GB{free}", (s.ram_mib / GIB).round()), &mut reasons);

    // CPU: the main thread, the render thread and the loader pools all want a core.
    let q = match s.threads {
        0..=3 => Quality::VeryLow,
        4..=5 => Quality::Low,
        6..=7 => Quality::Medium,
        8..=11 => Quality::High,
        _ => Quality::Ultra,
    };
    cap(q, format!("{} CPU threads", s.threads), &mut reasons);

    // 4K displays cost four times the pixels of 1080p: one step down unless the card is an
    // Ultra-class card with the memory for it.
    if let Some((w, h)) = s.display
        && w * h >= 3840 * 2160
        && tier > Quality::Low
        && !(class == Some(Quality::Ultra) && s.vram_mib.is_some_and(|v| v >= 15.5 * GIB))
    {
        tier = tier.lower();
        reasons.push(format!("{w}x{h} display: one step down, {}", tier_label(tier)));
    }

    Recommendation { tier, reasons }
}

fn name_or(n: &str) -> &str {
    if n.trim().is_empty() { "unknown" } else { n }
}

/// The highest tier a GPU is known to carry, from its name; `None` = not recognised.
pub fn gpu_class(name: &str) -> Option<Quality> {
    let n = name.to_ascii_lowercase();
    let has = |s: &str| n.contains(s);
    // NVIDIA desktop / laptop.
    if has("nvidia") || has("geforce") {
        return Some(if has("rtx 50") || has("rtx 40") {
            if has("4050") || has("4060") || has("5050") || has("5060") { Quality::High } else { Quality::Ultra }
        } else if has("rtx 30") {
            if has("3050") || has("3060") { Quality::High } else { Quality::Ultra }
        } else if has("rtx 20") || has("gtx 16") {
            Quality::High
        } else if has("gtx 10") {
            if has("1050") { Quality::Medium } else { Quality::High }
        } else if has("gtx 9") {
            if has("980") { Quality::Medium } else { Quality::Low }
        } else if has("mx") || has("gtx 7") || has("gtx 6") || has("gt ") {
            Quality::VeryLow
        } else {
            Quality::High
        });
    }
    // AMD.
    if has("radeon") || has("amd") {
        return Some(if has("rx 79") || has("rx 78") || has("rx 69") || has("rx 68") || has("rx 90") {
            Quality::Ultra
        } else if has("rx 77") || has("rx 76") || has("rx 67") || has("rx 66") || has("rx 5700") || has("rx 5600") || has("rx 5500") {
            Quality::High
        } else if has("rx 59") || has("rx 58") || has("rx 57") || has("rx 48") || has("rx 47") || has("vega 64") || has("vega 56") || has("rx 65") || has("rx 64") {
            Quality::Medium
        } else if has("rx 5") || has("rx 4") || has("r9 ") || has("r7 ") || has("vega") {
            Quality::Low
        } else {
            Quality::High
        });
    }
    // Intel Arc (discrete); Iris/UHD are integrated and caught by the adapter kind.
    if has("arc") && has("intel") {
        return Some(if has("b5") || has("b7") || has("a77") || has("a75") || has("a7") { Quality::High } else { Quality::Medium });
    }
    if has("intel") {
        return Some(Quality::VeryLow);
    }
    None
}

/// Typical device-local memory (MiB) for a card by name, when the backend cannot say (DX12 / GL).
pub fn vram_estimate(name: &str, kind: GpuKind) -> Option<f32> {
    let n = name.to_ascii_lowercase();
    let has = |s: &str| n.contains(s);
    if kind == GpuKind::Integrated {
        return Some(2048.0);
    }
    let gb = if has("4090") || has("5090") || has("3090") || has("7900") || has("6900") || has("6800") {
        16.0
    } else if has("4080") || has("5080") || has("4070 ti") || has("3080") || has("7800") || has("6700") || has("5700") {
        12.0
    } else if has("1080 ti") || has("2080 ti") {
        11.0
    } else if has("4070") || has("5070") || has("3060") || has("3070") || has("2080") || has("2070") || has("2060") || has("1080") || has("1070") || has("1660") || has("580") || has("570") || has("480") || has("470") || has("5600") || has("6600") || has("7600") {
        8.0
    } else if has("1060") || has("980 ti") {
        6.0
    } else if has("960") || has("970") || has("1050") || has("1650") || has("3050") {
        4.0
    } else {
        return None;
    };
    Some(gb * 1024.0)
}

pub fn tier_label(q: Quality) -> &'static str {
    match q {
        Quality::VeryLow => "Very Low",
        Quality::Low => "Low",
        Quality::Medium => "Medium",
        Quality::High => "High",
        Quality::Ultra => "Ultra",
    }
}

/// Every budget the client scales with the tier. High keeps the values the client shipped with
/// before hardware scaling, so a High machine is unchanged.
#[derive(Clone, Debug, PartialEq)]
pub struct TierKnobs {
    pub quality: Quality,
    // --- textures (`crate::texstream`) ---
    /// Texture pool (MiB) the tier starts with (written into the player's settings at first
    /// launch; the VRAM guard still caps it at 37.5 % of the card).
    pub texture_pool_mib: f32,
    /// Added to every wanted mip level (1 = every texture one level coarser, a quarter of the bytes).
    pub texture_mip_bias: f32,
    /// No texture resident above this size (px per side; 0 = no cap).
    pub max_texture_px: u32,
    /// Texture uploads per frame (MiB) and background loads in flight.
    pub texture_upload_mib: f32,
    pub texture_loads_in_flight: usize,
    // --- GPU uploads of meshes and other render assets (`RenderAssetBytesPerFrame`) ---
    pub upload_mib_per_frame: f32,
    // --- streaming (`world::stream::StreamSettings`, `world::tier::TierSettings`) ---
    /// Multiplies every region's streaming radius (detail distance).
    pub stream_radius_scale: f32,
    /// Multiplies every LOD switch / cull distance.
    pub lod_distance_scale: f32,
    pub steady_spawns_per_frame: usize,
    /// Loading-screen tier budget (ms) and spawns per frame, before pacing. Medium and up keep
    /// the shipped 25 ms (their load pacing is off: speed first; §5.4 — 12 ms made High load
    /// 26 s instead of 15 with no smoother screen); the paced low tiers start at 8 ms.
    pub initial_budget_ms: f32,
    pub initial_spawns_per_frame: usize,
    /// Behind a travel curtain.
    pub covered_budget_ms: f32,
    pub covered_spawns_per_frame: usize,
    pub cell_spawns_per_frame: usize,
    pub despawns_per_frame: usize,
    /// Tiers kept warm (RAM) after unloading, and tiers loading at once.
    pub warm_tiers: usize,
    pub max_loading: usize,
    /// Tiers loading at once while the world's initial set loads behind the launcher's menus or a
    /// loading screen (nobody is playing, so frame time does not matter); [`Self::max_loading`]
    /// returns once the world is playable. The streamer backs it off by memory stage
    /// (`world::stream::load_slots`). `OPENHL_INITIAL_MAX_LOADING` overrides it.
    pub load_max_loading: usize,
    /// Frame times (ms) the loading screen's pacing aims between: the budgets grow under `ok`
    /// and shrink above `slow`, so frames settle near `slow`. 14 / 18 = a 60 fps loading screen
    /// (hardware-scaling.md §5.3: 17 / 26 settled at ~25 ms).
    pub load_frame_ok_ms: f32,
    pub load_frame_slow_ms: f32,
    /// Share of the big budgets the pacing starts at (shipped 0.25): the first frames' spawn burst
    /// was the 2 s stall of §5.3, so every tier starts small and lets the controller grow.
    pub load_pace_start: f32,
    /// Main-thread budget for material assignment behind the loading screen (ms).
    pub loading_material_ms: f32,
    // --- lighting ---
    /// Shadowed local lights at once and their shadow-view budget (`usize::MAX` = the card's).
    pub local_shadow_lights: usize,
    pub local_shadow_views: usize,
    /// Real-time fixture lights at once (`objects::light`).
    pub fixture_lights: usize,
    /// Main-thread budgets of the GI bake and refresh (ms per frame).
    pub gi_bake_ms: f32,
    pub gi_refresh_ms: f32,
    // --- crowds (the NPC perf round's knobs, docs/design/living-npcs.md §8; `net::npcs` reads them
    //     from `ScalingKnobs` through `hw::crowd`: NPC_DRAW_M, NPC_SHADOW_M, OPENHL_NPC_URO_SCALE) ---
    /// NPCs beyond this (m) are neither drawn nor animated.
    pub npc_draw_m: f32,
    /// NPC shadow range (m, on screen).
    pub npc_shadow_m: f32,
    /// Scales the animation-rate (URO) thresholds (> 1 = lower rates nearer).
    pub npc_uro_scale: f32,
    // --- worker threads ---
    /// Texture install-read threads (`crate::texpool`), before the core-count rule.
    pub tex_threads: usize,
}

impl TierKnobs {
    pub fn for_quality(q: Quality) -> Self {
        match q {
            Quality::VeryLow => TierKnobs {
                quality: q,
                texture_pool_mib: 1000.0,
                texture_mip_bias: 1.0,
                max_texture_px: 1024,
                texture_upload_mib: 8.0,
                texture_loads_in_flight: 8,
                upload_mib_per_frame: 12.0,
                stream_radius_scale: 0.65,
                lod_distance_scale: 0.85,
                steady_spawns_per_frame: 200,
                initial_budget_ms: 8.0,
                initial_spawns_per_frame: 2500,
                covered_budget_ms: 8.0,
                covered_spawns_per_frame: 1000,
                cell_spawns_per_frame: 250,
                despawns_per_frame: 600,
                warm_tiers: 0,
                max_loading: 2,
                load_max_loading: 6,
                load_frame_ok_ms: 14.0,
                load_frame_slow_ms: 18.0,
                load_pace_start: 0.05,
                loading_material_ms: 6.0,
                local_shadow_lights: 0,
                local_shadow_views: 0,
                fixture_lights: 8,
                gi_bake_ms: 8.0,
                gi_refresh_ms: 2.0,
                npc_draw_m: 25.0,
                npc_shadow_m: 8.0,
                npc_uro_scale: 1.5,
                tex_threads: 2,
            },
            Quality::Low => TierKnobs {
                quality: q,
                texture_pool_mib: 1500.0,
                texture_mip_bias: 0.0,
                max_texture_px: 1024,
                texture_upload_mib: 12.0,
                texture_loads_in_flight: 12,
                upload_mib_per_frame: 16.0,
                stream_radius_scale: 0.8,
                lod_distance_scale: 1.0,
                steady_spawns_per_frame: 300,
                initial_budget_ms: 8.0,
                initial_spawns_per_frame: 4000,
                covered_budget_ms: 10.0,
                covered_spawns_per_frame: 1500,
                cell_spawns_per_frame: 400,
                despawns_per_frame: 800,
                warm_tiers: 2,
                max_loading: 3,
                load_max_loading: 8,
                load_frame_ok_ms: 14.0,
                load_frame_slow_ms: 18.0,
                load_pace_start: 0.05,
                loading_material_ms: 8.0,
                local_shadow_lights: 1,
                local_shadow_views: 1,
                fixture_lights: 12,
                gi_bake_ms: 12.0,
                gi_refresh_ms: 3.0,
                npc_draw_m: 30.0,
                npc_shadow_m: 10.0,
                npc_uro_scale: 1.25,
                tex_threads: 2,
            },
            Quality::Medium => TierKnobs {
                quality: q,
                texture_pool_mib: 2250.0,
                texture_mip_bias: 0.0,
                max_texture_px: 2048,
                texture_upload_mib: 16.0,
                texture_loads_in_flight: 16,
                upload_mib_per_frame: 24.0,
                stream_radius_scale: 0.9,
                lod_distance_scale: 1.0,
                steady_spawns_per_frame: 400,
                initial_budget_ms: 25.0,
                initial_spawns_per_frame: 8000,
                covered_budget_ms: 12.0,
                covered_spawns_per_frame: 2000,
                cell_spawns_per_frame: 500,
                despawns_per_frame: 1000,
                warm_tiers: 4,
                max_loading: 3,
                load_max_loading: 12,
                load_frame_ok_ms: 14.0,
                load_frame_slow_ms: 18.0,
                load_pace_start: 0.05,
                loading_material_ms: 10.0,
                local_shadow_lights: 2,
                local_shadow_views: 2,
                fixture_lights: 16,
                gi_bake_ms: 20.0,
                gi_refresh_ms: 4.0,
                npc_draw_m: 40.0,
                npc_shadow_m: 15.0,
                npc_uro_scale: 1.0,
                tex_threads: 3,
            },
            Quality::High => TierKnobs {
                quality: q,
                texture_pool_mib: 3000.0,
                texture_mip_bias: 0.0,
                max_texture_px: 0,
                texture_upload_mib: 24.0,
                texture_loads_in_flight: 24,
                upload_mib_per_frame: 32.0,
                stream_radius_scale: 1.0,
                lod_distance_scale: 1.0,
                steady_spawns_per_frame: 500,
                initial_budget_ms: 25.0,
                initial_spawns_per_frame: 20000,
                covered_budget_ms: 14.0,
                covered_spawns_per_frame: 2500,
                cell_spawns_per_frame: 600,
                despawns_per_frame: 1000,
                warm_tiers: 6,
                max_loading: 3,
                load_max_loading: 12,
                load_frame_ok_ms: 14.0,
                load_frame_slow_ms: 18.0,
                load_pace_start: 0.05,
                loading_material_ms: 12.0,
                local_shadow_lights: usize::MAX,
                local_shadow_views: usize::MAX,
                fixture_lights: 24,
                gi_bake_ms: 30.0,
                gi_refresh_ms: 6.0,
                npc_draw_m: 40.0,
                npc_shadow_m: 15.0,
                npc_uro_scale: 1.0,
                tex_threads: 3,
            },
            Quality::Ultra => TierKnobs {
                quality: q,
                texture_pool_mib: 4500.0,
                texture_mip_bias: 0.0,
                max_texture_px: 0,
                texture_upload_mib: 32.0,
                texture_loads_in_flight: 32,
                upload_mib_per_frame: 48.0,
                stream_radius_scale: 1.0,
                lod_distance_scale: 1.0,
                steady_spawns_per_frame: 600,
                initial_budget_ms: 25.0,
                initial_spawns_per_frame: 20000,
                covered_budget_ms: 14.0,
                covered_spawns_per_frame: 2500,
                cell_spawns_per_frame: 600,
                despawns_per_frame: 1000,
                warm_tiers: 8,
                max_loading: 4,
                load_max_loading: 12,
                load_frame_ok_ms: 14.0,
                load_frame_slow_ms: 18.0,
                load_pace_start: 0.05,
                loading_material_ms: 12.0,
                local_shadow_lights: usize::MAX,
                local_shadow_views: usize::MAX,
                fixture_lights: 32,
                gi_bake_ms: 30.0,
                gi_refresh_ms: 6.0,
                npc_draw_m: 40.0, // today's NPC_DRAW_M: Ultra keeps the shipped crowd (coordinator, RC21)
                npc_shadow_m: 15.0,
                npc_uro_scale: 1.0,
                tex_threads: 4,
            },
        }
    }
}

impl TierKnobs {
    /// The tier's knobs on a machine with `ram_mib` of system memory and `free_mib` free at launch
    /// (rc162-mem, 1.0.3: [`super::memory::usable_ram_class`]). The low-memory classes keep the
    /// tier's render preset and every other budget, with the CPU-side memory ones capped so the
    /// client fits beside Windows and the player's other programs; a machine with 24 GB and
    /// 12 GB free gets [`Self::for_quality`] unchanged. `OPENHL_HW_RAM_BUDGETS=0` = off.
    pub fn for_machine(q: Quality, ram_mib: f32, free_mib: f32) -> Self {
        let k = Self::for_quality(q);
        if super::memory::ram_budgets_enabled() { k.capped_for_ram(super::memory::usable_ram_class(ram_mib, free_mib)) } else { k }
    }

    /// [`Self::for_machine`]'s caps (pure, for the tests).
    pub fn capped_for_ram(mut self, class: super::memory::RamClass) -> Self {
        use super::memory::RamClass;
        if class <= RamClass::Sixteen {
            self.warm_tiers = self.warm_tiers.min(RAM_16_WARM_TIERS);
            // 12 at once took the 1.0.11 report laptop (6.4 GB free) from normal to critical
            // 20 s into its load, and the rest of the set then loaded a tier at a time.
            self.load_max_loading = self.load_max_loading.min(RAM_16_LOAD_SLOTS.max(self.max_loading));
        }
        if class <= RamClass::Small {
            let low = Self::for_quality(Quality::Low.min(self.quality));
            self.warm_tiers = self.warm_tiers.min(low.warm_tiers);
            self.texture_loads_in_flight = self.texture_loads_in_flight.min(low.texture_loads_in_flight);
            self.max_loading = self.max_loading.min(low.max_loading);
            self.load_max_loading = self.load_max_loading.min(low.load_max_loading);
        }
        if class == RamClass::Tiny {
            self.warm_tiers = 0;
            self.max_loading = self.max_loading.min(2);
            self.load_max_loading = self.load_max_loading.min(4);
        }
        self
    }
}

/// 16 GB machines: tiers loading at once while the world first loads.
pub const RAM_16_LOAD_SLOTS: usize = 6;

/// Low-memory machines: tiers kept warm after unloading (Low's 2; High keeps 6).
pub const RAM_16_WARM_TIERS: usize = 2;
// (1.0.3, scratch/lowmem runs base-low12 vs new1-low, Medium at the castle spawn, 12 threads: Low's
// 0.8 streaming reach and 4 instead of 12 tiers loading at once behind the loading screen kept
// the same meshes (21809 / 772 MiB vs 21939 / 754 MiB) and the same peak working set (5654 vs
// 5630 MiB) and loaded 3 s slower, so neither is a low-memory cap.)
// (rc162-mem: a 2250 MiB texture-pool cap for 16 GB machines was measured, scratch/notes/
// rc162-mem-protocol.md: no working-set or private-bytes difference over the session route, so the
// pool stays the tier's and textures are not made blurrier for nothing.)

#[cfg(test)]
mod tests {
    use super::*;

    fn specs(gpu: &str, kind: GpuKind, vram_gb: Option<f32>, ram_gb: f32, threads: usize, display: Option<(u32, u32)>) -> Specs {
        Specs { gpu_name: gpu.into(), gpu_kind: kind, vram_mib: vram_gb.map(|g| g * 1024.0), ram_mib: ram_gb * 1024.0, ram_free_mib: None, threads, display }
    }

    fn with_free(mut s: Specs, free_gb: f32) -> Specs {
        s.ram_free_mib = Some(free_gb * 1024.0);
        s
    }

    #[test]
    fn hl_minimum_spec_is_low() {
        let r = recommend(&specs("NVIDIA GeForce GTX 960", GpuKind::Discrete, Some(4.0), 16.0, 4, Some((1920, 1080))));
        assert_eq!(r.tier, Quality::Low, "{:?}", r.reasons);
        let r = recommend(&specs("AMD Radeon RX 470 Graphics", GpuKind::Discrete, Some(4.0), 16.0, 8, Some((1920, 1080))));
        assert_eq!(r.tier, Quality::Low, "{:?}", r.reasons);
    }

    #[test]
    fn hl_recommended_spec_is_high() {
        let r = recommend(&specs("NVIDIA GeForce GTX 1080 Ti", GpuKind::Discrete, Some(11.0), 16.0, 12, Some((1920, 1080))));
        assert_eq!(r.tier, Quality::High, "{:?}", r.reasons);
        let r = recommend(&specs("AMD Radeon RX 5700 XT", GpuKind::Discrete, Some(8.0), 16.0, 12, Some((2560, 1440))));
        assert_eq!(r.tier, Quality::High, "{:?}", r.reasons);
    }

    #[test]
    fn this_pc_class_machines() {
        // RTX 3070 8 GB, 28 threads, 64 GB: High (the memory rule), unchanged from today's default.
        let r = recommend(&specs("NVIDIA GeForce RTX 3070", GpuKind::Discrete, Some(8.0), 64.0, 28, Some((2560, 1440))));
        assert_eq!(r.tier, Quality::High, "{:?}", r.reasons);
        let r = recommend(&specs("NVIDIA GeForce RTX 4090", GpuKind::Discrete, Some(24.0), 64.0, 32, Some((3840, 2160))));
        assert_eq!(r.tier, Quality::Ultra, "{:?}", r.reasons);
        // A 12 GB 4070 at 4K steps down to High.
        let r = recommend(&specs("NVIDIA GeForce RTX 4070", GpuKind::Discrete, Some(12.0), 32.0, 16, Some((3840, 2160))));
        assert_eq!(r.tier, Quality::High, "{:?}", r.reasons);
    }

    #[test]
    fn weak_machines_get_the_safety_tier() {
        let r = recommend(&specs("Intel(R) UHD Graphics 770", GpuKind::Integrated, None, 16.0, 16, Some((1920, 1080))));
        assert_eq!(r.tier, Quality::VeryLow, "{:?}", r.reasons);
        let r = recommend(&specs("NVIDIA GeForce RTX 3060", GpuKind::Discrete, Some(12.0), 8.0, 12, Some((1920, 1080))));
        assert_eq!(r.tier, Quality::VeryLow, "{:?}", r.reasons);
        let r = recommend(&specs("NVIDIA GeForce GTX 1060 3GB", GpuKind::Discrete, Some(3.0), 16.0, 8, Some((1920, 1080))));
        assert_eq!(r.tier, Quality::VeryLow, "{:?}", r.reasons);
        // Unknown VRAM on an unknown discrete card: Low, never higher.
        let r = recommend(&specs("Some Future GPU", GpuKind::Discrete, None, 32.0, 16, None));
        assert_eq!(r.tier, Quality::Low, "{:?}", r.reasons);
    }

    #[test]
    fn reasons_name_every_component() {
        let r = recommend(&specs("NVIDIA GeForce GTX 960", GpuKind::Discrete, Some(4.0), 16.0, 4, Some((1920, 1080))));
        assert_eq!(r.reasons.len(), 4, "{:?}", r.reasons);
        assert!(r.reasons.iter().any(|s| s.starts_with("graphics memory 4.0 GB: Low")), "{:?}", r.reasons);
        assert!(r.reasons.iter().any(|s| s.contains("4 CPU threads: Low")), "{:?}", r.reasons);
    }

    #[test]
    fn vram_estimates_cover_hl_spec_cards() {
        assert_eq!(vram_estimate("NVIDIA GeForce GTX 960", GpuKind::Discrete), Some(4096.0));
        assert_eq!(vram_estimate("Radeon RX 470", GpuKind::Discrete), Some(8192.0));
        assert_eq!(vram_estimate("Intel Iris Xe", GpuKind::Integrated), Some(2048.0));
        assert_eq!(vram_estimate("Mystery", GpuKind::Discrete), None);
    }

    #[test]
    fn high_knobs_match_the_shipped_defaults() {
        let k = TierKnobs::for_quality(Quality::High);
        assert_eq!((k.texture_pool_mib, k.texture_upload_mib, k.texture_loads_in_flight), (3000.0, 24.0, 24));
        assert_eq!((k.upload_mib_per_frame, k.steady_spawns_per_frame, k.covered_budget_ms, k.covered_spawns_per_frame), (32.0, 500, 14.0, 2500));
        assert_eq!((k.cell_spawns_per_frame, k.despawns_per_frame, k.warm_tiers, k.max_loading), (600, 1000, 6, 3));
        assert_eq!((k.fixture_lights, k.gi_bake_ms, k.gi_refresh_ms, k.tex_threads), (24, 30.0, 6.0, 3));
        assert_eq!((k.stream_radius_scale, k.lod_distance_scale, k.max_texture_px), (1.0, 1.0, 0));
    }

    /// rc162-mem: a 16 GB machine keeps its tier's preset with the memory budgets capped; 24 GB and
    /// up keep the tier's knobs exactly (what a 32 GB High machine looks like does not change).
    #[test]
    fn ram_caps_only_touch_16_gb_machines() {
        use super::super::memory::{RamClass, ram_class};
        let gib = |g: f32| g * 1024.0;
        for q in Quality::ALL {
            let base = TierKnobs::for_quality(q);
            for ram in [24.0, 31.8, 63.7] {
                assert_eq!(base.clone().capped_for_ram(ram_class(gib(ram))), base, "{q:?} at {ram} GB");
            }
            let k16 = base.clone().capped_for_ram(RamClass::Sixteen);
            assert_eq!(k16.quality, q);
            assert!(k16.warm_tiers <= RAM_16_WARM_TIERS, "{q:?}");
            assert_eq!((k16.texture_pool_mib, k16.stream_radius_scale, k16.max_texture_px, k16.local_shadow_lights, k16.fixture_lights), (base.texture_pool_mib, base.stream_radius_scale, base.max_texture_px, base.local_shadow_lights, base.fixture_lights));
        }
        // A 16 GB High machine: High's preset and pool, Low's warm tiers.
        let k = TierKnobs::for_quality(Quality::High).capped_for_ram(ram_class(gib(15.9)));
        assert_eq!((k.quality, k.texture_pool_mib, k.warm_tiers), (Quality::High, 3000.0, 2));
        // HL's recommended 16 GB spec is still recommended High (the render preset).
        let r = recommend(&specs("NVIDIA GeForce GTX 1080 Ti", GpuKind::Discrete, Some(11.0), 15.9, 12, Some((1920, 1080))));
        assert_eq!(r.tier, Quality::High, "{:?}", r.reasons);
    }

    /// 1.0.2 report: Ryzen 5 7535HS (12 threads), RTX 4050 Laptop 6 GB, 15.3 GB RAM with 6.2 GB
    /// free at launch. Was rated "system memory 15 GB: Ultra"; now the free RAM is in the rating.
    #[test]
    fn the_reporters_laptop() {
        let s = with_free(specs("NVIDIA GeForce RTX 4050 Laptop GPU", GpuKind::Discrete, Some(6.0), 15.3, 12, Some((1920, 1080))), 6.2);
        let r = recommend(&s);
        assert_eq!(r.tier, Quality::Medium, "{:?}", r.reasons);
        assert!(r.reasons.iter().any(|l| l == "system memory 15 GB, 6.2 GB free: Medium"), "{:?}", r.reasons);
        // 7.7 GB free (the other launch): High by memory, Medium by the 6 GB card.
        let r = recommend(&with_free(s.clone(), 7.7));
        assert_eq!(r.tier, Quality::Medium, "{:?}", r.reasons);
        assert!(r.reasons.iter().any(|l| l.ends_with("7.7 GB free: High")), "{:?}", r.reasons);
        // Budgets: the low-memory class, Medium's preset.
        let k = TierKnobs::for_quality(Quality::Medium).capped_for_ram(super::super::memory::usable_ram_class(15.3 * 1024.0, 6.2 * 1024.0));
        assert_eq!(k.quality, Quality::Medium);
        assert_eq!(k.texture_pool_mib, 2250.0);
        assert!(k.warm_tiers <= RAM_16_WARM_TIERS, "{k:?}");
        // Little free: steps further.
        assert_eq!(recommend(&with_free(s.clone(), 4.0)).tier, Quality::Low);
        assert_eq!(recommend(&with_free(s, 2.5)).tier, Quality::VeryLow);
    }

    /// The loading-time slots: never fewer than the play value, growing with the tier, 12 (the
    /// shipped `initial_max_loading`) from Medium up and on the 1.0.10 reporter's 16 GB laptop
    /// (1.0.3: 4 vs 12 slots there, same peak working set), fewer only in the small memory classes.
    #[test]
    fn loading_slots_follow_tier_and_memory_class() {
        use super::super::memory::RamClass;
        let mut last = 0;
        for q in Quality::ALL {
            let k = TierKnobs::for_quality(q);
            assert!(k.load_max_loading >= k.max_loading && k.load_max_loading >= last, "{q:?}");
            last = k.load_max_loading;
            for class in [RamClass::Tiny, RamClass::Small, RamClass::Sixteen] {
                let c = k.clone().capped_for_ram(class);
                assert!(c.load_max_loading >= c.max_loading && c.load_max_loading <= k.load_max_loading, "{q:?} {class:?}");
            }
        }
        let laptop = TierKnobs::for_quality(Quality::Medium).capped_for_ram(super::super::memory::usable_ram_class(15.3 * 1024.0, 6.2 * 1024.0));
        assert_eq!((laptop.max_loading, laptop.load_max_loading), (3, 6));
        assert_eq!(TierKnobs::for_quality(Quality::High).capped_for_ram(RamClass::Tiny).load_max_loading, 4);
    }

    /// An 8 GB machine with a 4 GB card: Very Low, Very Low's budgets.
    #[test]
    fn an_8_gb_machine() {
        let s = with_free(specs("NVIDIA GeForce GTX 1650", GpuKind::Discrete, Some(4.0), 7.8, 8, Some((1920, 1080))), 3.5);
        let r = recommend(&s);
        assert_eq!(r.tier, Quality::VeryLow, "{:?}", r.reasons);
        let k = TierKnobs::for_quality(r.tier).capped_for_ram(super::super::memory::usable_ram_class(7.8 * 1024.0, 3.5 * 1024.0));
        assert_eq!((k.warm_tiers, k.texture_pool_mib), (0, 1000.0));
    }

    /// The owner's 64 GB dev PC gets what it gets today: High, High's knobs unchanged.
    #[test]
    fn the_64_gb_dev_pc_is_unchanged() {
        let s = with_free(specs("NVIDIA GeForce RTX 3070", GpuKind::Discrete, Some(8.0), 63.7, 28, Some((1920, 1080))), 30.0);
        let r = recommend(&s);
        assert_eq!(r.tier, Quality::High, "{:?}", r.reasons);
        let class = super::super::memory::usable_ram_class(63.7 * 1024.0, 30.0 * 1024.0);
        assert_eq!(TierKnobs::for_quality(Quality::High).capped_for_ram(class), TierKnobs::for_quality(Quality::High));
        // With an unknown free figure too.
        assert_eq!(recommend(&specs("NVIDIA GeForce RTX 3070", GpuKind::Discrete, Some(8.0), 63.7, 28, Some((1920, 1080)))).tier, Quality::High);
    }

    #[test]
    fn knobs_are_monotonic_down_the_tiers() {
        let ks: Vec<TierKnobs> = Quality::ALL.iter().map(|q| TierKnobs::for_quality(*q)).collect();
        for w in ks.windows(2) {
            let (lo, hi) = (&w[0], &w[1]);
            assert!(lo.texture_pool_mib <= hi.texture_pool_mib, "{:?} <= {:?}", lo.quality, hi.quality);
            assert!(lo.upload_mib_per_frame <= hi.upload_mib_per_frame);
            assert!(lo.steady_spawns_per_frame <= hi.steady_spawns_per_frame);
            assert!(lo.stream_radius_scale <= hi.stream_radius_scale);
            assert!(lo.fixture_lights <= hi.fixture_lights);
            assert!(lo.gi_bake_ms <= hi.gi_bake_ms);
            assert!(lo.warm_tiers <= hi.warm_tiers);
            assert!(lo.texture_mip_bias >= hi.texture_mip_bias);
        }
    }
}
