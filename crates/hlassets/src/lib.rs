//! Finds the player's Hogwarts Legacy install and reads content from it.
//! Nothing read here is ever written into the repository.
//!
//! Runtime asset core (docs/design/runtime-assets.md): [`provider`] (one package
//! namespace over IoStore + legacy paks), [`zen`] (UE4.27 zen packages),
//! [`props`] (tagged properties), [`decode`] (textures, static meshes, levels,
//! materials → plain structs), [`cache`] (optional decoded-blob cache),
//! [`export`] (the M2/M2.5 file formats the client already loads),
//! [`worldindex`] (regions/tiers from HL's streaming sets) and [`verify`]
//! (golden comparison against hlconv's output). Engine-neutral: no Bevy types.

// rc109/rc111: room acoustics over HL's Wwise rooms and portals (client sounds, server voice relay).
pub mod acoustics;
// Asset-gap audit (`openhl assets audit`, docs/design/asset-gaps.md).
pub mod audit;
pub mod cache;
// Cascade (`P_*` systems) on the spell-VFX runtime: waterfalls, mist, drips, steam, fountains.
pub mod cascade;
// Verify / repair of the runtime cache (`openhl prepare --verify|--repair`).
pub mod cachecheck;
pub mod decode;
pub mod dxbc;
pub mod dxvm;
pub mod export;
pub mod gamedb;
pub mod iostore;
pub mod locate;
// Native `hlconv music` (M5b): music_graph.json + music/<id>.ogg from the install.
pub mod music;
pub mod niagara;
pub mod oodle;
pub mod pak;
pub mod physmat;
pub mod props;
pub mod provider;
pub mod reader;
pub mod reverb;
pub mod verify;
pub mod verify_skel;
pub mod worldindex;
pub mod wwise;
pub mod sfx;
pub mod vo;
// HL's enemy combat barks: DialogueEvent -> per-voice line ids (server::enemy_barks).
pub mod vo_events;
// HL's line -> dialogue-media table (`<locale>/waveinfo.bin`), the join `vo` resolves lines through.
pub mod waveinfo;
pub mod shaderlib;
pub mod zen;
