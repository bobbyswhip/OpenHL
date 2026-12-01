#define_import_path bevy_pbr::openhl_prepass_globals

// OpenHL patch (rc176 fade): the globals as the prepass view layout binds them (prepass/mod.rs:
// binding 1; the main view layout binds them at 11). One declaration for every prepass shader that
// needs the time (bevy_pbr mesh_functions `openhl_fade_level`, OpenHL's wind / grass prepasses).
#import bevy_render::globals::Globals

@group(0) @binding(1) var<uniform> prepass_globals: Globals;
