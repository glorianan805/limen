// SPIRV-Cross #2637: translate the upstream reproducer using the bundled ABI.
#include "spirv_msl.hpp"
#include <fstream>
#include <iterator>
#include <stdexcept>
#include <vector>
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    std::ifstream input(argv[1], std::ios::binary);
    std::vector<char> bytes((std::istreambuf_iterator<char>(input)), {});
    if (bytes.empty() || bytes.size() % 4) return 2;
    std::vector<uint32_t> words(bytes.size() / 4);
    std::copy(bytes.begin(), bytes.end(), reinterpret_cast<char*>(words.data()));
    SPIRV_CROSS_NAMESPACE::CompilerMSL compiler(std::move(words));
    auto options = compiler.get_msl_options();
    options.set_msl_version(3, 0);
    options.argument_buffers = true;
    options.argument_buffers_tier = SPIRV_CROSS_NAMESPACE::CompilerMSL::Options::ArgumentBuffersTier::Tier2;
    compiler.set_msl_options(options);
    // MoltenVK supplies layout counts for unsized combined-sampler arrays.
    // The public shader alone lacks that layout; 32 covers its constant indices.
    auto bind_arrays = [&](const auto &resources) { for (const auto &resource : resources) {
        const auto &type = compiler.get_type(resource.type_id);
        if (!type.array.empty() && type.array.back() == 0) {
            SPIRV_CROSS_NAMESPACE::MSLResourceBinding binding;
            binding.stage = spv::ExecutionModelFragment;
            binding.desc_set = compiler.get_decoration(resource.id, spv::DecorationDescriptorSet);
            binding.binding = compiler.get_decoration(resource.id, spv::DecorationBinding);
            binding.count = 32;
            binding.msl_texture = binding.binding * 128;
            binding.msl_sampler = binding.msl_texture + 32;
            binding.msl_buffer = binding.msl_texture;
            compiler.add_msl_resource_binding(binding);
        }
    } };
    const auto resources = compiler.get_shader_resources();
    bind_arrays(resources.sampled_images);
    bind_arrays(resources.storage_buffers);
    bind_arrays(resources.uniform_buffers);
    std::ofstream output(argv[2]);
    output << compiler.compile();
    if (!output) throw std::runtime_error("could not write MSL");
}
