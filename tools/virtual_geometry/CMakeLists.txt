cmake_minimum_required(VERSION 3.24)
project(CyberpunkVR_VirtualGeometry LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_library(vg_core STATIC
    src/vg_builder.cpp
    src/vg_c_api.cpp
    src/vg_lod_chain.cpp
    src/vg_hierarchy.cpp
    src/vg_giant_api.cpp
    ../../externals/meshoptimizer/src/allocator.cpp
    ../../externals/meshoptimizer/src/clusterizer.cpp
    ../../externals/meshoptimizer/src/meshletutils.cpp
    ../../externals/meshoptimizer/src/meshletcodec.cpp
    ../../externals/meshoptimizer/src/vertexcodec.cpp
    ../../externals/meshoptimizer/src/partition.cpp
    ../../externals/meshoptimizer/src/spatialorder.cpp
    ../../externals/meshoptimizer/src/indexgenerator.cpp
    ../../externals/meshoptimizer/src/simplifier.cpp
    ../../externals/meshoptimizer/src/vcacheoptimizer.cpp
)
target_include_directories(vg_core PUBLIC include)
if(MSVC)
    target_compile_options(vg_core PRIVATE /W3 /O2 /EHsc)
endif()

add_executable(vg_tests src/vg_tests.cpp)
target_link_libraries(vg_tests PRIVATE vg_core)

add_executable(vg_build src/vg_build_cli.cpp)
target_link_libraries(vg_build PRIVATE vg_core)

add_executable(vg_d3d12_harness src/vg_d3d12_harness.cpp)
target_link_libraries(vg_d3d12_harness PRIVATE vg_core d3d12 dxgi)

add_executable(vg_lod_tool src/vg_lod_tool.cpp)
target_link_libraries(vg_lod_tool PRIVATE vg_core)
add_executable(vg_lod_tests src/vg_lod_tests.cpp)
target_link_libraries(vg_lod_tests PRIVATE vg_core)
add_executable(vg_tree_tests src/vg_tree_tests.cpp)
target_link_libraries(vg_tree_tests PRIVATE vg_core)
add_executable(vg_cache_tests src/vg_cache_tests.cpp)
target_link_libraries(vg_cache_tests PRIVATE vg_core)
add_executable(vram_check src/vram_check.cpp)
target_link_libraries(vram_check PRIVATE d3d12 dxgi d3dcompiler)
add_executable(critical_path src/critical_path.cpp)
target_link_libraries(critical_path PRIVATE advapi32)
add_executable(vg_quality src/vg_quality.cpp)
add_executable(vg_giant src/vg_giant.cpp)
target_link_libraries(vg_giant PRIVATE vg_core)
if(MSVC)
    target_compile_options(vg_giant PRIVATE /W3 /O2 /EHsc /arch:AVX2)
endif()

# vg_giant_view's shaders, out of rust/shaders/hlsl/vg_giant.hlsl
file(GLOB CVR_DXC_FOUND "$ENV{ProgramFiles\(x86\)}/Windows Kits/10/bin/10.*/x64/dxc.exe")
if(CVR_DXC_FOUND)
    list(SORT CVR_DXC_FOUND)
    list(GET CVR_DXC_FOUND -1 CVR_DXC)
    set(GIANT_HLSL ${CMAKE_CURRENT_SOURCE_DIR}/../../rust/shaders/hlsl/vg_giant.hlsl)
    set(GIANT_DIR ${CMAKE_BINARY_DIR}/giant)
    file(MAKE_DIRECTORY ${GIANT_DIR})
    foreach(ENTRY roots:cs turn:cs nodes:cs groups:cs clusters:cs draws:cs mesh:ms color:ps)
        string(REPLACE ":" ";" ENTRY ${ENTRY})
        list(GET ENTRY 0 NAME)
        list(GET ENTRY 1 STAGE)
        add_custom_command(OUTPUT ${GIANT_DIR}/${NAME}.dxil DEPENDS ${GIANT_HLSL}
            COMMAND ${CVR_DXC} -nologo -T ${STAGE}_6_5 -E ${NAME} -O3 -WX -Fo ${GIANT_DIR}/${NAME}.dxil ${GIANT_HLSL})
        list(APPEND GIANT_DXIL ${GIANT_DIR}/${NAME}.dxil)
    endforeach()
    add_executable(vg_giant_view src/vg_giant_view.cpp ${GIANT_DXIL})
    target_include_directories(vg_giant_view PRIVATE include)
    target_compile_definitions(vg_giant_view PRIVATE CVR_GIANT_SHADERS="${GIANT_DIR}")
    target_link_libraries(vg_giant_view PRIVATE vg_core d3d12 dxgi)
endif()
