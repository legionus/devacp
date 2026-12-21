// SPDX-License-Identifier: GPL-2.0-or-later

//! ACP agent recipe registry, customizable Podman container builds,
//! availability probing, and non-destructive rc preset persistence.

pub mod build_config;
pub mod builder;
pub mod persist;
pub mod probe;
pub mod recipes;
