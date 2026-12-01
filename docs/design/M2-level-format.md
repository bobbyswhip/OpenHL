# Level cache format (contract between hlconv `level` and the client loader)

Location: `%LOCALAPPDATA%\OpenHL\cache\<build_id>\levels\<level_key>\`
(`<level_key>` = sanitized name, e.g. `courtyard`). Never inside the repo.

```
levels/<level_key>/
  level.json
  meshes/<mesh_key>.glb               one per unique static mesh (LOD0 + optional LODs)
  meshes/<mesh_key>.json              sidecar: source path, bounds, material slots, collision
  materials/<MI_name>.json + *.ktx2   same format as M1 (tools/hlconv/README.md): GPU-ready KTX2
                                      textures (BCn pass-through, all mips) + variants/bakes.
                                      Caches from before 2026-09-29 hold *.png instead; the client
                                      still reads those (slow CPU path, 1024 px cap).
```

## Coordinates
Everything in `level.json` and the collision data is ALREADY in the glb
convention from tools/hlconv/README.md: glTF Y-up, right-handed, metres
(`gltf = (ue.x, ue.z, ue.y) * 0.01`, `q = (x, z, y, -w)`). The loader applies
no further conversion. `origin` gives the UE-space point (cm) that maps to
glTF (0,0,0) for this level: all positions are `convert(ue_pos - origin)`,
keeping values small for f32.

## level.json
```json
{
  "format": 1,
  "name": "courtyard",
  "origin_ue_cm": [354430.0, -443246.0, -83000.0],
  "sources": ["/Game/Levels/.../Some.umap", "..."],
  "meshes": {
    "<mesh_key>": { "path": "/Game/.../SM_Foo", "glb": "meshes/<mesh_key>.glb",
                    "sidecar": "meshes/<mesh_key>.json" }
  },
  "instances": [
    { "mesh": "<mesh_key>",
      "materials": ["MI_A", null],          // per-slot override or null = mesh default
      "transforms": [[tx,ty,tz, qx,qy,qz,qw, sx,sy,sz], ...],
      "collision": true,                     // false = visual only (foliage, decals)
      "source": "ActorName.ComponentName" }
  ],
  "lights": [
    { "type": "directional|point|spot|sky", "t": [tx,ty,tz, qx,qy,qz,qw],
      "color": [r,g,b], "intensity": 0.0, "intensity_units": "ue",
      "radius": 0.0, "inner_deg": 0.0, "outer_deg": 0.0, "shadows": true }
  ],
  "player_start": [tx,ty,tz, yaw_deg]
}
```

## meshes/<mesh_key>.json (sidecar)
```json
{
  "path": "/Game/.../SM_Foo",
  "bounds": { "min": [x,y,z], "max": [x,y,z] },
  "material_slots": ["MI_A", "MI_B"],
  "collision": {
    "shapes": [
      { "type": "box",     "center": [x,y,z], "rotation": [qx,qy,qz,qw], "half_extents": [x,y,z] },
      { "type": "sphere",  "center": [x,y,z], "radius": r },
      { "type": "capsule", "center": [x,y,z], "rotation": [qx,qy,qz,qw], "radius": r, "half_height": h },
      { "type": "convex",  "points": [[x,y,z], ...] }
    ],
    "use_trimesh": false          // true = no simple collision; loader builds a trimesh from LOD0/lowest LOD
  }
}
```
Shape coordinates are in the mesh's local space (glb convention); the loader
applies each instance's transform (including non-uniform scale).
