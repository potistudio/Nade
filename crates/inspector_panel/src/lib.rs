//! Properties (inspector) panel: typed messages, property groups and the view.

mod draggable_number;
mod edit;
mod fonts;
mod message;
mod state;
mod target;
mod view;

pub use edit::{EditContext, EditOutcome, apply_layer_edit};
pub use message::{
	AnimatorColorTarget, AnimatorKeyGroup, AnimatorOptionalProp, EffectEdit, EffectTarget, FillKind, InspectorMessage,
	OpenTypeFeatureKind, PropertyGroup, Section, TextAnimatorEdit, TextEdit, TextPropertyKeyGroup,
};
pub use state::InspectorUi;
pub use target::{CompositionChoice, InspectorTarget, LayerTarget, ParentChoice, SolidAsset};
pub use view::{font_picker_id, view};
