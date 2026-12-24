// SPDX-License-Identifier: BSD-3-Clause
// Reproduce backdrop_reach_cpp.tsv using the original pinned C++ headers.
// g++ -std=c++23 -I <Medusa-compositor>/src -I <Cutefish-Toolkit>/src backdrop_reach_oracle.cpp -o oracle
// ./oracle  (the TSV fixture adds two descriptive comment lines)
#include "render/damage.h"
#include <cstdio>
int main(){
    for(bool enabled:{false,true}) for(float sigma:{0.01f,1.2f,4.0f,30.0f,90.0f})
        for(double scale:{1.0,1.25,1.5,1.75,2.0,3.0,4.0})
            for(bool reflect:{false,true}) {
                cutefish::render::GlassParams g;
                g.enabled=enabled; g.blurSigma=sigma; g.plainSigma=sigma;
                g.rim=reflect ? 1.0f : 0.0f;
                g.rimStyle=reflect ? cutefish::render::GlassRim::Reflection : cutefish::render::GlassRim::Line;
                auto r=cutefish::render::backdropReach(g,scale);
                printf("%d %.9g %.9g %d %.9g %.9g %d %d %d\n",enabled,sigma,scale,reflect,
                       cutefish::render::backdropSupport(g),cutefish::render::backdropQuality(g,scale),
                       cutefish::render::backdropKernelReach(g,scale),r.shown,r.read);
            }
}
