// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

pub mod auto_join;
pub mod bindings;
pub mod call_backend;
pub mod ntgcalls;

pub use call_backend::TelegramNtgBackend;
pub use ntgcalls::NtgCall;
