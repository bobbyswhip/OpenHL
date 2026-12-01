#define_import_path openhl::vfx_instance

// Instanced mesh particles (render/vfx_instances.rs): one entry per template slot, 96 bytes.
// The material binds an array<VfxInstance> storage buffer; a template vertex reads its slot's
// entry (vertex attribute `OpenhlVfxSlot`). Unused slots are all zero: their vertices collapse to
// the origin and rasterize nothing.
struct VfxInstance {
    // Rows of the Bevy-space affine model matrix.
    model_x: vec4<f32>,
    model_y: vec4<f32>,
    model_z: vec4<f32>,
    // Linear particle colour.
    color: vec4<f32>,
    // DynamicMaterial parameters.
    dynp: vec4<f32>,
    // NormalizedAge, per-particle random (no trailing digit in field names: naga_oil's namer
    // renames `uv1` to `uv1_` in imported modules).
    age_rand: vec2<f32>,
    // OpenHL (spellvfx stream A): two DynamicMaterialParameter channels from slots 1-3 picked
    // by the material's master (spellvfx/render.rs `dyn_pick`); was padding (zero).
    dynq: vec2<f32>,
}

fn vfx_instance_position(i: VfxInstance, p: vec3<f32>) -> vec3<f32> {
    let q = vec4<f32>(p, 1.0);
    return vec3<f32>(dot(i.model_x, q), dot(i.model_y, q), dot(i.model_z, q));
}

// Normals through the model's linear part (particle scales are near uniform).
fn vfx_instance_normal(i: VfxInstance, n: vec3<f32>) -> vec3<f32> {
    let w = vec3<f32>(dot(i.model_x.xyz, n), dot(i.model_y.xyz, n), dot(i.model_z.xyz, n));
    let l = length(w);
    return select(vec3<f32>(0.0, 1.0, 0.0), w / l, l > 1e-8);
}
