//! `baresip` `ctrl_tcp` JSON-RPC netstring client, config generator, and process supervisor.

pub mod client;
pub mod config_gen;
pub mod netstring;
pub mod process;
pub mod protocol;

pub use client::{BaresipClient, BaresipClientConfig};
pub use config_gen::{
    detect_baresip_module_path, render_accounts, render_config, write_baresip_dir, AudioMode,
    BaresipRenderConfig,
};
pub use netstring::{encode_netstring, NetstringDecoder, NetstringError};
pub use process::{detect_baresip_bin, BaresipProcess, BaresipProcessConfig};
pub use protocol::{CtrlCommand, CtrlEvent, CtrlMessage, CtrlResponse};
