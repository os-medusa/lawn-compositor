// Independent compatibility oracle: same expressions as src/xwayland/xwm.cpp.
// No X server, file-system cache, or test data outside this process.
#include <cstdio>
#include <cstdint>
#include <functional>
#include <string_view>
int main() {
    const std::uint32_t icon[] = {1, 1, 0x80ff4000};
    const std::uint32_t extra[] = {1, 1, 0x80ff4000, 2, 1, 0xff00aa11, 0x00001122};
    for (const auto bytes : {std::string_view{}, std::string_view{"a\0b",3},
             std::string_view{reinterpret_cast<const char*>(icon),sizeof(icon)},
             std::string_view{reinterpret_cast<const char*>(extra),sizeof(extra)}})
        std::printf("icon-%016zx.png\n",std::hash<std::string_view>{}(bytes));
}
