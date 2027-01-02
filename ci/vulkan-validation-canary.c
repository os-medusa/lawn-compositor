// SPDX-License-Identifier: BSD-3-Clause
/* Deliberate validation-only negative on an isolated CPU Vulkan device:
 * prove the layer's own configured logger works with no app messenger.
 * No commands, memory allocation, display, or native device access. */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#define CHECK(x) do{if((x)!=VK_SUCCESS)abort();}while(0)
int main(void){
    const char *layer="VK_LAYER_KHRONOS_validation";
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.pApplicationName="Lawn validation logger canary",.apiVersion=VK_API_VERSION_1_3};
    VkInstanceCreateInfo ci={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app,.enabledLayerCount=1,.ppEnabledLayerNames=&layer};
    VkInstance instance;CHECK(vkCreateInstance(&ci,NULL,&instance));uint32_t count=0;CHECK(vkEnumeratePhysicalDevices(instance,&count,NULL));if(count!=1)abort();VkPhysicalDevice gpu;CHECK(vkEnumeratePhysicalDevices(instance,&count,&gpu));
    VkPhysicalDeviceProperties p;vkGetPhysicalDeviceProperties(gpu,&p);if(p.deviceType!=VK_PHYSICAL_DEVICE_TYPE_CPU)abort();
    vkGetPhysicalDeviceQueueFamilyProperties(gpu,&count,NULL);VkQueueFamilyProperties *qs=calloc(count,sizeof(*qs));if(!qs)abort();vkGetPhysicalDeviceQueueFamilyProperties(gpu,&count,qs);
    uint32_t family=UINT32_MAX;for(uint32_t i=0;i<count;++i)if(qs[i].queueCount&&(qs[i].queueFlags&VK_QUEUE_GRAPHICS_BIT)){family=i;break;}free(qs);if(family==UINT32_MAX)abort();
    float priority=1.f;VkDeviceQueueCreateInfo q={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,.queueCount=1,.queueFamilyIndex=family,.pQueuePriorities=&priority};VkDeviceCreateInfo dci={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.queueCreateInfoCount=1,.pQueueCreateInfos=&q};VkDevice device;CHECK(vkCreateDevice(gpu,&dci,NULL,&device));
    // Invalid zero-sized buffer is never allocated/bound/submitted. This
    // negative call deliberately exercises the layer logger, not the renderer.
    VkBufferCreateInfo bad={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=0,.usage=VK_BUFFER_USAGE_TRANSFER_SRC_BIT,.sharingMode=VK_SHARING_MODE_EXCLUSIVE};
    VkBuffer buffer=VK_NULL_HANDLE;VkResult r=vkCreateBuffer(device,&bad,NULL,&buffer);
    if(r==VK_SUCCESS)vkDestroyBuffer(device,buffer,NULL);
    printf("EXPECTED_LOGGER_CANARY_COMPLETE vkCreateBuffer returned %d\n",(int)r);
    vkDestroyDevice(device,NULL);vkDestroyInstance(instance,NULL);return 0;
}
