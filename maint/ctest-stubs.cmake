# Lets cmake configure osmium-tool without its libraries. That is enough to list
# the tests. A build needs the real libraries.
macro(find_package)
endmacro()
function(set_pthread_on_target _target)
endfunction()
# The version decides whether the JSON test of fileinfo exists.
set(nlohmann_json_VERSION 3.11.3)
set(NLOHMANN_INCLUDE_DIR "${CMAKE_SOURCE_DIR}/src")
