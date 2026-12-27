# Tests of the fork's engine patches. No models, no network, no GPU.
#   cmake -S vendor/transcribe-cpp-sys/klava-tests -B <build dir>
#   cmake --build <build dir> --config Release --parallel
#   ctest --test-dir <build dir> -C Release --output-on-failure
cmake_minimum_required(VERSION 3.20)
project(klava_engine_tests LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
if(NOT CMAKE_BUILD_TYPE AND NOT CMAKE_CONFIGURATION_TYPES)
    set(CMAKE_BUILD_TYPE Release)
endif()

# The patched queues exist only in the AVX2 build of ggml-cpu with llamafile.
# The engine's own CMakeLists turns llamafile on; this project bypasses it.
set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
set(GGML_NATIVE OFF CACHE BOOL "" FORCE)
set(GGML_OPENMP OFF CACHE BOOL "" FORCE)
set(GGML_LLAMAFILE ON CACHE BOOL "" FORCE)
set(GGML_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(GGML_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
foreach(feature SSE42 AVX AVX2 BMI2 FMA F16C)
    set(GGML_${feature} ON CACHE BOOL "" FORCE)
endforeach()
add_subdirectory(../ggml ggml)
target_compile_definitions(ggml-cpu PRIVATE KLAVA_COUNT_QUEUES)

enable_testing()

add_executable(graph_queue graph_queue.cpp)
target_link_libraries(graph_queue PRIVATE ggml)
add_test(NAME graph_queue COMMAND graph_queue)

add_executable(caller_qos caller_qos.cpp)
target_include_directories(caller_qos PRIVATE ../src ../include)
find_package(Threads REQUIRED)
target_link_libraries(caller_qos PRIVATE Threads::Threads)
add_test(NAME caller_qos COMMAND caller_qos)

set_tests_properties(graph_queue caller_qos PROPERTIES TIMEOUT 300)
