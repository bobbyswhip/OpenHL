// SPDX-License-Identifier: AGPL-3.0-or-later
//! The hard limits (§1.2). Client and server both use [`Limits::DEFAULT`]; the struct exists so
//! tests can shrink a limit, never so a server can loosen one on a client.

use std::time::Duration;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    // image
    pub image_file_max: u64,
    pub image_dim_max: u32,
    pub image_pixels_max: u64,
    // sound / music
    pub sound_file_max: u64,
    pub sound_secs_max: u32,
    pub music_file_max: u64,
    pub music_secs_max: u32,
    pub audio_channels_max: u8,
    pub audio_rates: &'static [u32],
    /// Largest single Ogg packet (headers and audio).
    pub ogg_packet_max: usize,
    /// Largest comment header kept for validation (it is dropped from every canonical form).
    pub vorbis_comment_max: usize,
    /// Codebook entries summed over the setup header (bounds the decoder's Huffman tables).
    pub vorbis_codebook_entries_max: u64,
    /// VQ values (entries x dimensions) summed over the setup header (bounds the lookup tables).
    pub vorbis_vq_values_max: u64,
    // model
    pub model_file_max: u64,
    pub model_json_max: u64,
    pub model_nodes_max: u32,
    pub model_depth_max: u32,
    pub model_meshes_max: u32,
    /// Primitives after node instancing (one draw each).
    pub model_primitives_max: u32,
    pub model_vertices_max: u64,
    pub model_triangles_max: u64,
    pub model_materials_max: u32,
    pub model_textures_max: u32,
    pub model_samplers_max: u32,
    pub model_images_max: u32,
    pub model_image_pixels_max: u64,
    pub model_accessors_max: u32,
    pub model_buffer_views_max: u32,
    pub accessor_elements_max: u32,
    /// Every position within +-this many metres after node transforms.
    pub model_extent_m: f32,
    pub model_uv_max: f32,
    pub node_scale_max: f32,
    pub emissive_strength_max: f32,
    // manifest / pack
    pub manifest_max: u64,
    pub pack_entries_max: u32,
    pub pack_total_max: u64,
    pub version_len_max: usize,
    /// Per-asset validation budget the caller turns into a [`crate::Deadline`].
    pub asset_deadline: Duration,
}

impl Limits {
    pub const DEFAULT: Limits = Limits {
        image_file_max: 8 * MIB,
        image_dim_max: 2048,
        image_pixels_max: 4 * MIB,
        sound_file_max: 4 * MIB,
        sound_secs_max: 30,
        music_file_max: 16 * MIB,
        music_secs_max: 600,
        audio_channels_max: 2,
        audio_rates: &[22050, 24000, 32000, 44100, 48000],
        ogg_packet_max: 64 * KIB as usize,
        vorbis_comment_max: 64 * KIB as usize,
        vorbis_codebook_entries_max: 1 << 20,
        vorbis_vq_values_max: 4 << 20,
        model_file_max: 32 * MIB,
        model_json_max: 2 * MIB,
        model_nodes_max: 512,
        model_depth_max: 16,
        model_meshes_max: 128,
        model_primitives_max: 128,
        model_vertices_max: 250_000,
        model_triangles_max: 250_000,
        model_materials_max: 32,
        model_textures_max: 32,
        model_samplers_max: 32,
        model_images_max: 8,
        model_image_pixels_max: 16 * MIB,
        model_accessors_max: 4096,
        model_buffer_views_max: 4096,
        accessor_elements_max: 1 << 20,
        model_extent_m: 128.0,
        model_uv_max: 1024.0,
        node_scale_max: 1000.0,
        emissive_strength_max: 1000.0,
        manifest_max: 256 * KIB,
        pack_entries_max: 1024,
        pack_total_max: 2048 * MIB,
        version_len_max: 32,
        asset_deadline: Duration::from_secs(30),
    };
}

impl Default for Limits {
    fn default() -> Limits {
        Limits::DEFAULT
    }
}
