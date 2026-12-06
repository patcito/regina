//! Extraction roots. These modules also compile into the production crates.
#[path = "../server/crates/regina-proto/src/frame/bounds.rs"]
mod frame_bounds;
#[path = "../server/crates/regina-vt/src/scan/step.rs"]
mod scanner;
#[path = "../server/crates/regina-core/src/direct/gate/policy.rs"]
mod admission;
#[path = "../mobile/crates/regina-app/src/notify/budget.rs"]
mod budget;
#[path = "../mobile/crates/regina-app/src/settings/bounds.rs"]
mod settings;
#[path = "../shared/frame_header.rs"]
mod wire_header;
#[path = "../server/crates/regina-proto/src/ids/block.rs"]
mod ids;
#[path = "../server/crates/regina-core/src/config/duration.rs"]
mod duration;
