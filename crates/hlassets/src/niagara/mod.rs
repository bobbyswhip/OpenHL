//! Niagara (UE4.27, cooked) → engine-neutral data, plus a CPU runtime that runs HL's own
//! compiled scripts (docs/design/spell-vfx.md).
//!
//! - [`asset`]: `UNiagaraSystem` / `UNiagaraEmitter` / `UNiagaraScript` / renderer and data
//!   interface exports → [`asset::System`]. Everything the cooker keeps: VM bytecode, literal
//!   and parameter tables, data-set layouts, external-function bindings, curve LUTs, renderer
//!   properties.
//! - [`vm`]: a VectorVM interpreter (4.27 opcode set) over those tables.
//! - [`sim`]: system / emitter / particle simulation driving the VM the way
//!   `FNiagaraSystemInstance` does (system scripts → spawn infos → particle spawn + update).
//! - [`spells`]: HL's spell tool blueprints → which Niagara systems and Wwise events each
//!   stage (prep, muzzle, projectile, hit, blocked, terrain, fizzle) uses.
//!
//! GPU emitters (`ENiagaraSimTarget::GPUComputeSim`) are cooked as platform shaders only (no VM
//! bytecode); [`asset::Emitter::gpu`] carries their compile tags / parameters so the client can
//! rebuild the common module stacks (see the design doc for coverage).

pub mod asset;
pub mod castanim;
pub mod gpu;
pub mod scalability;
pub mod sim;
pub mod spells;
pub mod vm;
