// Native compiler regression for a discrete UBO descriptor array in the
// geometry fork's object-stage vertex wrapper, with robustness retained.
#include "spirv_msl.hpp"
#include <fstream>
#include <string_view>
#include <vector>

int main(int argc, char **argv) {
    if (argc != 3 && argc != 4) return 2;
    const bool robust = argc == 4 && std::string_view(argv[3]) == "--robust";
    if (argc == 4 && !robust) return 2;
    std::ifstream input(argv[1], std::ios::binary | std::ios::ate);
    auto bytes = input.tellg();
    if (!input || bytes <= 0 || bytes % 4) return 3;
    std::vector<uint32_t> words(static_cast<size_t>(bytes) / 4);
    input.seekg(0);
    if (!input.read(reinterpret_cast<char *>(words.data()), bytes)) return 4;
    SPIRV_CROSS_NAMESPACE::CompilerMSL compiler(std::move(words));
    auto options = compiler.get_msl_options();
    options.set_msl_version(3, 0);
    options.for_mesh_pipeline = compiler.get_execution_model() != spv::ExecutionModelGLCompute;
    options.robust_buffer_access2 = robust;
    options.input_primitive_type = decltype(options)::PrimitiveTopology::Triangles;
    compiler.set_msl_options(options);
    SPIRV_CROSS_NAMESPACE::MSLShaderInterfaceVariable position;
    position.location = 0;
    position.vecsize = 2;
    position.binding = 30;
    position.stride = 8;
    position.format = SPIRV_CROSS_NAMESPACE::MSL_SHADER_VARIABLE_FORMAT_FLOAT;
    compiler.add_msl_shader_input(position);
    std::ofstream output(argv[2]);
    output << compiler.compile();
    return output ? 0 : 5;
}
