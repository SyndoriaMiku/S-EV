//! Production S-EV TSF text service.

pub mod com_server;
pub mod input_processor;
pub mod registration;

pub use com_server::{
    DllCanUnloadNow, DllGetClassObject, DllMain, DllRegisterServer, DllUnregisterServer,
    live_objects,
};
pub use input_processor::{
    CompositionHost, KeyInput, KeyIntent, MAX_WORD_CHARS, TextService, config_allows,
    process_basename,
};
pub use registration::{
    RegistrationSystem, TsfError, register_machine_tip, register_machine_tip_with, tip_enabled,
    tip_registered, unregister_machine_tip, unregister_machine_tip_with,
};
