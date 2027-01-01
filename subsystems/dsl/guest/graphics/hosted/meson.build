# Copyright 2026 The DSX Authors
# SPDX-License-Identifier: Apache-2.0
#
# What the driver has where the guest's kernel is a program of the host. build.sh puts this folder
# into Mesa's tree with the files it takes from gfxstream's guest code (gfxstream/) and from the
# shared core (dsx/).

inc_hosted = include_directories('.', 'dsx', 'gfxstream', 'gfxstream/include')

files_hosted = files(
  'hosted_device.cpp',
  'x11_windows.cpp',
  'gfxstream/ChecksumCalculator.cpp',
  'gfxstream/ExtendedRenderControl.cpp',
  'gfxstream/GfxStreamRenderControl.cpp',
  'gfxstream/GfxStreamRenderControlConnection.cpp',
  'gfxstream/HvSocketStream.cpp',
  'gfxstream/Process.cpp',
  'gfxstream/Tracing.cpp',
  'gfxstream/glUtils.cpp',
  'gfxstream/renderControl_client_context.cpp',
  'gfxstream/renderControl_enc.cpp',
)

files_hosted += custom_target(
  'dsl-x11-window-v1-client-protocol.h',
  input : 'dsl-x11-window-v1.xml',
  output : 'dsl-x11-window-v1-client-protocol.h',
  command : [prog_wl_scanner, 'client-header', '@INPUT@', '@OUTPUT@'],
)
files_hosted += custom_target(
  'dsl-x11-window-v1-protocol.c',
  input : 'dsl-x11-window-v1.xml',
  output : 'dsl-x11-window-v1-protocol.c',
  command : [prog_wl_scanner, 'private-code', '@INPUT@', '@OUTPUT@'],
)
