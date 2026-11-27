// Native descriptor-lifetime control. This does not test Vulkan image sharing.
#include "gfxstream/memory/SharedMemory.h"

#include <cassert>
#include <cerrno>
#include <fcntl.h>
#include <unistd.h>

#include <cstdio>
#include <string>

using gfxstream::base::SharedMemory;

static void importSurvivesProducerClose() {
    const size_t page = getpagesize();
    SharedMemory source("gsi-" + std::to_string(getpid()), page);
    assert(source.create(0600) == 0);
    auto* sourceBytes = static_cast<unsigned char*>(source.get());
    sourceBytes[0] = 0x37;

    SharedMemory receiver("", page);
    assert(receiver.importFd(source.getFd(), page) == 0);
    assert(receiver.getFd() != source.getFd());
    auto* receiverBytes = static_cast<unsigned char*>(receiver.get());
    assert(receiverBytes[0] == 0x37);
    receiverBytes[1] = 0xa9;
    assert(sourceBytes[1] == 0xa9);
    source.close();
    assert(receiverBytes[0] == 0x37);

    SharedMemory moved(std::move(receiver));
    assert(!receiver.isOpen());
    assert(static_cast<unsigned char*>(moved.get())[1] == 0xa9);
}

static void invalidImportsKeepCallerDescriptor() {
    const size_t page = getpagesize();
    SharedMemory source("gsi-" + std::to_string(getpid()), page);
    assert(source.create(0600) == 0);
    SharedMemory tooLarge("", 2 * page);
    assert(tooLarge.importFd(source.getFd(), page) == -EINVAL);
    assert(!tooLarge.isOpen());
    SharedMemory badAlignment("", page);
    assert(badAlignment.importFd(source.getFd(), 3) == -EINVAL);
    assert(!badAlignment.isOpen());
    assert(fcntl(source.getFd(), F_GETFD) >= 0);
    assert(badAlignment.importFd(-1, page) == -EBADF);
}

static void importingTwiceKeepsFirstMapping() {
    const size_t page = getpagesize();
    SharedMemory source("gsi-" + std::to_string(getpid()), page);
    assert(source.create(0600) == 0);
    SharedMemory receiver("", page);
    assert(receiver.importFd(source.getFd(), page) == 0);
    void* firstMapping = receiver.get();
    assert(receiver.importFd(source.getFd(), page) == -EEXIST);
    assert(receiver.get() == firstMapping);
}

static void descriptorZeroClosesCorrectly() {
    const size_t page = getpagesize();
    SharedMemory source("gsi-" + std::to_string(getpid()), page);
    assert(source.create(0600) == 0);
    const int savedStdin = dup(STDIN_FILENO);
    assert(source.getFd() != STDIN_FILENO);
    close(STDIN_FILENO);
    SharedMemory receiver("", page);
    assert(receiver.importFd(source.getFd(), page) == 0);
    assert(receiver.getFd() == STDIN_FILENO);
    receiver.close();
    assert(fcntl(STDIN_FILENO, F_GETFD) == -1 && errno == EBADF);
    assert(fcntl(source.getFd(), F_GETFD) >= 0);
    if (savedStdin >= 0) {
        assert(dup2(savedStdin, STDIN_FILENO) == STDIN_FILENO);
        close(savedStdin);
    }
}

int main() {
    importSurvivesProducerClose();
    invalidImportsKeepCallerDescriptor();
    importingTwiceKeepsFirstMapping();
    descriptorZeroClosesCorrectly();
    puts("shared-memory import: lifetime, aliasing, rejection and ownership passed");
}
