project(rime-tsuzuri)
cmake_minimum_required(VERSION 3.10)

aux_source_directory(src tsuzuri_src)

add_library(rime-tsuzuri-objs OBJECT ${tsuzuri_src})
if(BUILD_SHARED_LIBS)
  set_target_properties(rime-tsuzuri-objs
    PROPERTIES
    POSITION_INDEPENDENT_CODE ON)
endif()

set(plugin_name rime-tsuzuri PARENT_SCOPE)
set(plugin_objs $<TARGET_OBJECTS:rime-tsuzuri-objs> PARENT_SCOPE)
set(plugin_deps ${rime_library} PARENT_SCOPE)
set(plugin_modules "tsuzuri" PARENT_SCOPE)
