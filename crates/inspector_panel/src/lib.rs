//! Properties (inspector) panel: typed messages, property groups and the view.

mod draggable_number;
mod edit;
mod fonts;
mod message;
mod presets;
mod state;
mod target;
mod view;

pub use edit::{EditContext, EditOutcome, apply_layer_edit};
pub use message::{
	AnimatorColorTarget, AnimatorKeyGroup, AnimatorOptionalProp, EffectEdit, EffectTarget, FillKind, InspectorMessage,
	OpenTypeFeatureKind, PropertyGroup, Section, TextAnimatorEdit, TextEdit, TextPropertyKeyGroup,
};
pub use presets::{default_preset_dir, delete_user_preset, load_user_presets, save_user_preset, user_preset_path};
pub use state::InspectorUi;
pub use target::{CompositionChoice, InspectorTarget, LayerTarget, ParentChoice};
pub use view::view;
