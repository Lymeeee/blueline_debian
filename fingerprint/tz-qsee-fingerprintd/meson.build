project('tz-qsee-fingerprintd', 'c',
  version: '0.1.0',
  default_options: [
    'c_std=gnu11',
    'warning_level=2',
  ]
)

cc = meson.get_compiler('c')
add_project_arguments('-Wno-unused-parameter', language: 'c')
glib_dep = dependency('glib-2.0', version: '>= 2.50')
gio_dep = dependency('gio-2.0', version: '>= 2.50')
gio_unix_dep = dependency('gio-unix-2.0', version: '>= 2.50')
thread_dep = dependency('threads')
dl_dep = cc.find_library('dl', required: false)

inc = include_directories('include')

# Core daemon sources
daemon_sources = [
  'src/main.c',
  'src/dbus_device.c',
  'src/listener_worker.c',
  'src/plugin_loader.c',
]

executable('tz-qsee-fingerprintd',
  daemon_sources,
  include_directories: inc,
  dependencies: [
    glib_dep,
    gio_dep,
    gio_unix_dep,
    thread_dep,
    dl_dep,
  ],
  install: true,
  install_dir: get_option('bindir')
)

# Plugins
subdir('plugins/fp4_icnf7312')
subdir('plugins/blueline_fpc1270')
