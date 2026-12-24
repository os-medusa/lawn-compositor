// SPDX-License-Identifier: BSD-3-Clause
// Reproduce overview_layout_cpp.tsv from the original source:
// compositor e6f5c43e3d4bf772a574af28801e6d5046f64766,
// Cutefish Toolkit ffbc7e715deead0f1a66db5b2bd6ab83b00586b5, GNU g++ 14.2.
// g++ -std=c++23 -O2 -I <compositor>/src -I <toolkit>/src overview_layout_oracle.cpp \
//   <compositor>/src/wm/overview/overview_layout.cpp <toolkit>/src/base/geometry.cpp -o oracle
// ./oracle > overview_layout_cpp.tsv
#include "wm/overview/overview_layout.h"
#include <array>
#include <cmath>
#include <iostream>
#include <random>

int main()
{
    using namespace cutefish;
    std::mt19937 random(7);
    const base::Rect area(40, 120, 1840, 900);
    for (int round = 0; round < 300; ++round) {
        std::uniform_int_distribution<int> count(1, 14), x(-200, 1800), y(-100, 1000),
            width(120, 1920), height(90, 1080);
        std::vector<base::Rect> windows;
        for (int i = count(random); i > 0; --i)
            windows.emplace_back(x(random), y(random), width(random), height(random));
        const double scale = std::array{1.0, 1.25, 1.5, 2.0}[round % 4];
        const auto result = wm::overview::spreadLayout(windows, area, 32, scale);
        std::cout << scale << '\t' << windows.size();
        for (const auto &w : windows)
            std::cout << '\t' << w.x() << ',' << w.y() << ',' << w.width() << ',' << w.height();
        for (const auto &r : result)
            std::cout << '\t' << std::lround(r.x() * scale) << ',' << std::lround(r.y() * scale)
                      << ',' << std::lround(r.width() * scale) << ',' << std::lround(r.height() * scale);
        std::cout << '\n';
    }
}
