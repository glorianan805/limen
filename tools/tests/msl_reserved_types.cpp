// Translate the upstream reserved-type fixture using the pinned SPIRV-Cross
// library. Exercise both ordinary bindings and MoltenVK's argument buffers.
#include "spirv_msl.hpp"
#include <fstream>
#include <iostream>
#include <vector>

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    std::ifstream input(argv[1], std::ios::binary | std::ios::ate);
    const auto size = input.tellg();
    if (!input || size <= 0 || size % 4) return 3;
    std::vector<uint32_t> words(static_cast<size_t>(size) / 4);
    input.seekg(0);
    if (!input.read(reinterpret_cast<char *>(words.data()), size)) return 4;
    for (bool argument_buffers : {false, true}) {
        SPIRV_CROSS_NAMESPACE::CompilerMSL compiler(words);
        auto options = compiler.get_msl_options();
        options.set_msl_version(3, 0);
        options.argument_buffers = argument_buffers;
        compiler.set_msl_options(options);
        std::ofstream output(std::string(argv[2]) +
                             (argument_buffers ? "-argument.metal" : "-direct.metal"));
        output << compiler.compile();
        if (!output) return 5;
    }
}
