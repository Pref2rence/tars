mod flow;
mod input;
mod support;

#[path = "../../../cli/tests/common/tools.rs"]
#[allow(dead_code)] // Shared HTTP and tool reply fixture for several test modules.
mod wire;

mod navigation;

mod approval;
mod ctrl_c_exit;
mod sessions;
