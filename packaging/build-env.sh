#!/usr/bin/env bash
# Copyright 2026 Reion Wong <reionwong@gmail.com>
# SPDX-License-Identifier: BSD-3-Clause
# Source before Cargo release build. All paths are compile-time, fixed for the
# packaged /usr installation; do not take security identities from runtime env.
export CUTEFISH_SHELL_DATA_DIR=/usr/share/lawn-compositor/shell
export LAWN_LOCALE_DIR=/usr/share/lawn-compositor/locale
export CUTEFISH_AUTH_HELPER=/usr/libexec/lawn-compositor/cutefish-auth-helper
export LAWN_PAM_SERVICE=lawn-auth
export CUTEFISH_DEPENDENCY_BINDIR=/usr/bin
export CUTEFISH_PORTAL_BACKEND=/usr/libexec/xdg-desktop-portal-cutefish
