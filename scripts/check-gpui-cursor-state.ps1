<#
.SYNOPSIS
No-op notice: Windows cursor ownership moved upstream into zed-industries/gpui.

.DESCRIPTION
Echo previously carried gpui-windows-cursor-stability.patch and extracted its
per-window handlers (handle_cursor_changed, handle_set_cursor) from
crates/gpui_windows/src/events.rs. That patch was dropped on the rebase to
standalone zed-industries/gpui (crate 0.3.0), which replaced it with centralized
ownership in WindowsPlatform::refresh_cursor
(crates/gpui_platform_windows/src/platform.rs) and
WindowsWindowInner::apply_cursor (crates/gpui_platform_windows/src/window.rs),
called from handle_set_cursor and restore_cursor_after_hide
(crates/gpui_platform_windows/src/window/events.rs).
#>
param([string]$ForkPath = (Join-Path $PSScriptRoot '..\..\zed-gpui-fork'))

$ErrorActionPreference = 'Stop'
Write-Host 'SKIP: gpui-windows-cursor-stability.patch was dropped; upstream zed-industries/gpui now handles cursor ownership via refresh_cursor (crates/gpui_platform_windows/src/platform.rs) and apply_cursor (crates/gpui_platform_windows/src/window.rs, window/events.rs).'
exit 0
