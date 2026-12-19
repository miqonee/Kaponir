//! Only this integration test compiles the contributions under detectors/.
#[path = "../../../detectors/community/mod.rs"]
mod community;
#[path = "../../../detectors/examples/context/detector.rs"]
mod context;
#[path = "../../../detectors/examples/simple/detector.rs"]
mod simple;
#[path = "../../../detectors/examples/structured/detector.rs"]
mod structured;
#[path = "../../../detectors/support.rs"]
mod support;
#[path = "../../../detectors/template/detector.rs"]
mod template;
