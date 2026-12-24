// SPDX-License-Identifier: GPL-2.0-or-later

//! ACP agent recipe registry, customizable Podman container builds,
//! availability probing, and non-destructive rc preset persistence.

pub(crate) mod build_config;
pub(crate) mod builder;
pub(crate) mod persist;
pub(crate) mod probe;
pub(crate) mod recipes;
