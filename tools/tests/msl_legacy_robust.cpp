// Translate small regressions through the exact bundled SPIRV-Cross ABI.
#include "spirv_msl.hpp"
#include <fstream>
#include <vector>
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    std::ifstream input(argv[1], std::ios::binary | std::ios::ate);
    auto bytes = input.tellg();
    if (!input || bytes <= 0 || bytes % 4) return 3;
    std::vector<uint32_t> words(static_cast<size_t>(bytes) / 4);
    input.seekg(0);
    if (!input.read(reinterpret_cast<char *>(words.data()), bytes)) return 4;
    SPIRV_CROSS_NAMESPACE::CompilerMSL compiler(std::move(words));
    auto options = compiler.get_msl_options();
    options.set_msl_version(3, 0);
    options.robust_buffer_access2 = true;
    compiler.set_msl_options(options);
    std::ofstream output(argv[2]);
    output << compiler.compile();
    return output ? 0 : 5;
}
