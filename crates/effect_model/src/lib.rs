//! # Effect model
//!
//! What an effect *is*, independent of what it is applied to: the [`EffectKind`] catalog with
//! its parameter definitions, an animatable [`LayerEffect`] instance, the ordered
//! [`EffectStack`] of them and the frame-frozen [`EvaluatedEffect`] the renderer runs.
//!
//! The model sits below every effect target (layers in `nade_domain`, text spans and glyphs in
//! `nade_typography`) and below the `Surface` executor (`nade_effects`), so neither has to
//! depend on the other. See `docs/architecture/text-rendering.md`.

mod effect;
mod stack;

pub use effect::{EffectCategory, EffectKind, EffectParam, EvaluatedEffect, LayerEffect, ParamKind};
pub use stack::EffectStack;
