// SPDX-License-Identifier: BSD-3-Clause
// Build against original e6f5c43 pointer_acceleration.cpp:
// g++ -std=c++23 -O2 -I <compositor>/src pointer_acceleration_oracle.cpp \
//   <compositor>/src/input/pointer_acceleration.cpp -o oracle
// ./oracle > pointer_acceleration_cpp.tsv
#include "input/pointer_acceleration.h"
#include <iomanip>
#include <iostream>
int main(){
    using namespace cutefish::input;
    std::cout << std::setprecision(17);
    for (int i=-12;i<=12;++i){
        const double speed=i/12.0;
        for (double v : {0.0,0.01,0.05,0.25,0.5,1.0,2.0,4.0,8.0,12.0,16.0,20.0,40.0})
            std::cout<<"gain\t"<<speed<<'\t'<<v<<'\t'<<pointerGain(v,speed)<<'\n';
        for (int dpi : {0,400,800,1000,1600,3200}){
            auto points=accelerationPoints(dpi,speed);
            std::cout<<"profile\t"<<speed<<'\t'<<dpi<<'\t'<<points.step;
            for (double p:points.points) std::cout<<'\t'<<p;
            std::cout<<'\n';
        }
    }
}
