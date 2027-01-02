// SPDX-License-Identifier: BSD-3-Clause
/* Independent LavaPipe qualification probe, not compositor production code. */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <inttypes.h>
#define CHECK(x) do { VkResult r_=(x); if(r_!=VK_SUCCESS){fprintf(stderr,"%s returned %d\n",#x,(int)r_);exit(1);} } while(0)
#define REQUIRE(x) do {if(!(x)){fprintf(stderr,"REQUIRE %s\n",#x);exit(1);}}while(0)
static unsigned errors;
static VkBool32 VKAPI_PTR debug(VkDebugUtilsMessageSeverityFlagBitsEXT s,VkDebugUtilsMessageTypeFlagsEXT t,const VkDebugUtilsMessengerCallbackDataEXT *d,void *u) {
    (void)t;(void)u;
    if(s & VK_DEBUG_UTILS_MESSAGE_SEVERITY_ERROR_BIT_EXT){++errors;fprintf(stderr,"VALIDATION_ERROR: %s\n",d->pMessage);}
    return VK_FALSE;
}
static int extension(const VkExtensionProperties *e,uint32_t n,const char *name) {
    for(uint32_t i=0;i<n;++i) if(!strcmp(e[i].extensionName,name))return 1;
    return 0;
}
static void memprops(const char *kind,const VkExternalMemoryProperties *p) {
    printf("EXTERNAL_MEMORY %s features=0x%x import=%u export=%u dedicated_only=%u compatible=0x%x reexport=0x%x\n",
        kind,p->externalMemoryFeatures,
        !!(p->externalMemoryFeatures&VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT),
        !!(p->externalMemoryFeatures&VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT),
        !!(p->externalMemoryFeatures&VK_EXTERNAL_MEMORY_FEATURE_DEDICATED_ONLY_BIT),
        p->compatibleHandleTypes,p->exportFromImportedHandleTypes);
}
static void external_buffer(VkPhysicalDevice p,const char *label,VkExternalMemoryHandleTypeFlagBits type) {
    VkPhysicalDeviceExternalBufferInfo in={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_BUFFER_INFO,.usage=VK_BUFFER_USAGE_TRANSFER_SRC_BIT|VK_BUFFER_USAGE_TRANSFER_DST_BIT,.handleType=type};
    VkExternalBufferProperties out={.sType=VK_STRUCTURE_TYPE_EXTERNAL_BUFFER_PROPERTIES};
    vkGetPhysicalDeviceExternalBufferProperties(p,&in,&out);memprops(label,&out.externalMemoryProperties);
}
static void external_sync(VkPhysicalDevice p,const char *label,VkExternalSemaphoreHandleTypeFlagBits type) {
    VkPhysicalDeviceExternalSemaphoreInfo in={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO,.handleType=type};
    VkExternalSemaphoreProperties out={.sType=VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES};
    vkGetPhysicalDeviceExternalSemaphoreProperties(p,&in,&out);
    printf("EXTERNAL_SEMAPHORE %s binary_features=0x%x import=%u export=%u compatible=0x%x reexport=0x%x\n",label,out.externalSemaphoreFeatures,!!(out.externalSemaphoreFeatures&VK_EXTERNAL_SEMAPHORE_FEATURE_IMPORTABLE_BIT),!!(out.externalSemaphoreFeatures&VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT),out.compatibleHandleTypes,out.exportFromImportedHandleTypes);
}
static void external_fence(VkPhysicalDevice p,const char *label,VkExternalFenceHandleTypeFlagBits type) {
    VkPhysicalDeviceExternalFenceInfo in={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_FENCE_INFO,.handleType=type};
    VkExternalFenceProperties out={.sType=VK_STRUCTURE_TYPE_EXTERNAL_FENCE_PROPERTIES};
    vkGetPhysicalDeviceExternalFenceProperties(p,&in,&out);
    printf("EXTERNAL_FENCE %s features=0x%x import=%u export=%u compatible=0x%x reexport=0x%x\n",label,out.externalFenceFeatures,!!(out.externalFenceFeatures&VK_EXTERNAL_FENCE_FEATURE_IMPORTABLE_BIT),!!(out.externalFenceFeatures&VK_EXTERNAL_FENCE_FEATURE_EXPORTABLE_BIT),out.compatibleHandleTypes,out.exportFromImportedHandleTypes);
}
static void external_image(VkPhysicalDevice p,VkFormat format,const char *label,uint64_t mod,VkImageUsageFlags usage) {
    VkPhysicalDeviceImageDrmFormatModifierInfoEXT modifier={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,.drmFormatModifier=mod,.sharingMode=VK_SHARING_MODE_EXCLUSIVE};
    VkPhysicalDeviceExternalImageFormatInfo ext={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,.pNext=&modifier,.handleType=VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    VkPhysicalDeviceImageFormatInfo2 in={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,.pNext=&ext,.format=format,.type=VK_IMAGE_TYPE_2D,.tiling=VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,.usage=usage};
    VkExternalImageFormatProperties extout={.sType=VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
    VkImageFormatProperties2 out={.sType=VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2,.pNext=&extout};
    VkResult r=vkGetPhysicalDeviceImageFormatProperties2(p,&in,&out);
    char name[160];snprintf(name,sizeof(name),"%s modifier=%016" PRIx64 " usage=0x%x",label,mod,usage);
    printf("EXTERNAL_IMAGE_QUERY %s result=%d\n",name,(int)r);
    if(r==VK_SUCCESS)memprops(name,&extout.externalMemoryProperties);
    else REQUIRE(r==VK_ERROR_FORMAT_NOT_SUPPORTED);
}
static void unmodified_image(VkPhysicalDevice p,VkFormat format,const char *label,VkImageTiling tiling,VkImageUsageFlags usage,VkExternalMemoryHandleTypeFlagBits handle,const char *handle_label) {
    VkPhysicalDeviceExternalImageFormatInfo ext={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,.handleType=handle};
    VkPhysicalDeviceImageFormatInfo2 in={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,.pNext=&ext,.format=format,.type=VK_IMAGE_TYPE_2D,.tiling=tiling,.usage=usage};
    VkExternalImageFormatProperties ep={.sType=VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
    VkImageFormatProperties2 out={.sType=VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2,.pNext=&ep};
    VkResult r=vkGetPhysicalDeviceImageFormatProperties2(p,&in,&out);
    char name[160];snprintf(name,sizeof(name),"%s %s tiling=%s usage=0x%x",label,handle_label,tiling==VK_IMAGE_TILING_LINEAR?"LINEAR":"OPTIMAL",usage);
    printf("UNMODIFIED_EXTERNAL_IMAGE %s result=%d\n",name,(int)r);
    if(r==VK_SUCCESS)memprops(name,&ep.externalMemoryProperties);else REQUIRE(r==VK_ERROR_FORMAT_NOT_SUPPORTED);
}
static void format_probe(VkPhysicalDevice p,VkFormat format,const char *label,int has_mod,int has_dma,int has_opaque) {
    VkFormatProperties2 props={.sType=VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2};
    VkDrmFormatModifierPropertiesListEXT list={.sType=VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT};
    if(has_mod) props.pNext=&list;
    vkGetPhysicalDeviceFormatProperties2(p,format,&props);
    printf("FORMAT %s optimal=0x%x linear=0x%x storage=%u sampled=%u color_attachment=%u modifier_count=%u\n",label,
      props.formatProperties.optimalTilingFeatures,props.formatProperties.linearTilingFeatures,
      !!(props.formatProperties.optimalTilingFeatures&VK_FORMAT_FEATURE_STORAGE_IMAGE_BIT),
      !!(props.formatProperties.optimalTilingFeatures&VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT),
      !!(props.formatProperties.optimalTilingFeatures&VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT),list.drmFormatModifierCount);
    /* A Vulkan LINEAR/OPTIMAL image query is not evidence for a
     * DRM-format-modifier image, even if a handle is importable. */
    for(unsigned t=0;t<2;++t){
      VkImageTiling tiling=t?VK_IMAGE_TILING_LINEAR:VK_IMAGE_TILING_OPTIMAL;
      VkImageUsageFlags usage[2]={VK_IMAGE_USAGE_SAMPLED_BIT,VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT};
      for(unsigned u=0;u<2;++u){
        if(has_dma)unmodified_image(p,format,label,tiling,usage[u],VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,"DMA_BUF");
        if(has_opaque)unmodified_image(p,format,label,tiling,usage[u],VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT,"OPAQUE_FD");
      }
    }
    if(!has_mod){printf("DRM_MODIFIERS %s extension-not-advertised, NOT_QUERIED\n",label);return;}
    if(!list.drmFormatModifierCount)return;
    REQUIRE(list.drmFormatModifierCount<4096);
    list.pDrmFormatModifierProperties=calloc(list.drmFormatModifierCount,sizeof(*list.pDrmFormatModifierProperties));REQUIRE(list.pDrmFormatModifierProperties);
    vkGetPhysicalDeviceFormatProperties2(p,format,&props);
    for(uint32_t i=0;i<list.drmFormatModifierCount;++i){
      VkDrmFormatModifierPropertiesEXT *m=&list.pDrmFormatModifierProperties[i];
      printf("DRM_MODIFIER %s %016" PRIx64 " planes=%u features=0x%x\n",label,m->drmFormatModifier,m->drmFormatModifierPlaneCount,m->drmFormatModifierTilingFeatures);
      if(has_dma){external_image(p,format,label,m->drmFormatModifier,VK_IMAGE_USAGE_SAMPLED_BIT);external_image(p,format,label,m->drmFormatModifier,VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT);}
    }
    free(list.pDrmFormatModifierProperties);
}
int main(void) {
    uint32_t loader=0;CHECK(vkEnumerateInstanceVersion(&loader));REQUIRE(loader>=VK_API_VERSION_1_3);
    printf("LOADER Vulkan %u.%u.%u\n",VK_API_VERSION_MAJOR(loader),VK_API_VERSION_MINOR(loader),VK_API_VERSION_PATCH(loader));
    uint32_t n=0;CHECK(vkEnumerateInstanceLayerProperties(&n,NULL));VkLayerProperties *layers=calloc(n,sizeof(*layers));REQUIRE(layers);CHECK(vkEnumerateInstanceLayerProperties(&n,layers));
    int validation=0;for(uint32_t i=0;i<n;++i){printf("INSTANCE_LAYER %s\n",layers[i].layerName);if(!strcmp(layers[i].layerName,"VK_LAYER_KHRONOS_validation"))validation=1;} free(layers);REQUIRE(validation);
    CHECK(vkEnumerateInstanceExtensionProperties(NULL,&n,NULL));VkExtensionProperties *ie=calloc(n,sizeof(*ie));REQUIRE(ie);CHECK(vkEnumerateInstanceExtensionProperties(NULL,&n,ie));REQUIRE(extension(ie,n,VK_EXT_DEBUG_UTILS_EXTENSION_NAME));printf("INSTANCE VK_KHR_display=%d\n",extension(ie,n,VK_KHR_DISPLAY_EXTENSION_NAME));free(ie);
    const char *layer="VK_LAYER_KHRONOS_validation",*ext=VK_EXT_DEBUG_UTILS_EXTENSION_NAME;
    VkDebugUtilsMessengerCreateInfoEXT dbg={.sType=VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT,.messageSeverity=VK_DEBUG_UTILS_MESSAGE_SEVERITY_ERROR_BIT_EXT,.messageType=VK_DEBUG_UTILS_MESSAGE_TYPE_GENERAL_BIT_EXT|VK_DEBUG_UTILS_MESSAGE_TYPE_VALIDATION_BIT_EXT|VK_DEBUG_UTILS_MESSAGE_TYPE_PERFORMANCE_BIT_EXT,.pfnUserCallback=debug};
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.pApplicationName="Lawn private Vulkan qualification",.apiVersion=VK_API_VERSION_1_3};
    VkInstanceCreateInfo ci={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pNext=&dbg,.pApplicationInfo=&app,.enabledLayerCount=1,.ppEnabledLayerNames=&layer,.enabledExtensionCount=1,.ppEnabledExtensionNames=&ext};
    VkInstance instance;CHECK(vkCreateInstance(&ci,NULL,&instance));
    PFN_vkCreateDebugUtilsMessengerEXT make=(PFN_vkCreateDebugUtilsMessengerEXT)vkGetInstanceProcAddr(instance,"vkCreateDebugUtilsMessengerEXT");
    PFN_vkDestroyDebugUtilsMessengerEXT destroy=(PFN_vkDestroyDebugUtilsMessengerEXT)vkGetInstanceProcAddr(instance,"vkDestroyDebugUtilsMessengerEXT");REQUIRE(make&&destroy);VkDebugUtilsMessengerEXT messenger;CHECK(make(instance,&dbg,NULL,&messenger));
    CHECK(vkEnumeratePhysicalDevices(instance,&n,NULL));REQUIRE(n==1);VkPhysicalDevice p;CHECK(vkEnumeratePhysicalDevices(instance,&n,&p));
    CHECK(vkEnumerateDeviceExtensionProperties(p,NULL,&n,NULL));VkExtensionProperties *de=calloc(n,sizeof(*de));REQUIRE(de);CHECK(vkEnumerateDeviceExtensionProperties(p,NULL,&n,de));
    const char *focus[]={"VK_EXT_physical_device_drm","VK_EXT_image_drm_format_modifier","VK_EXT_external_memory_dma_buf","VK_KHR_external_memory_fd","VK_KHR_external_semaphore_fd","VK_KHR_external_fence_fd","VK_EXT_queue_family_foreign","VK_EXT_external_memory_host","VK_KHR_timeline_semaphore","VK_KHR_synchronization2","VK_KHR_dynamic_rendering"};
    for(size_t i=0;i<sizeof(focus)/sizeof(focus[0]);++i)printf("DEVICE_EXTENSION %s=%d\n",focus[i],extension(de,n,focus[i]));
    int drm=extension(de,n,VK_EXT_PHYSICAL_DEVICE_DRM_EXTENSION_NAME),mod=extension(de,n,VK_EXT_IMAGE_DRM_FORMAT_MODIFIER_EXTENSION_NAME),dma=extension(de,n,VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME),memfd=extension(de,n,VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME),semfd=extension(de,n,VK_KHR_EXTERNAL_SEMAPHORE_FD_EXTENSION_NAME),fencefd=extension(de,n,VK_KHR_EXTERNAL_FENCE_FD_EXTENSION_NAME);
    for(uint32_t i=0;i<n;++i)printf("DEVICE_EXTENSION_ALL %s\n",de[i].extensionName);
    free(de);
    VkPhysicalDeviceDrmPropertiesEXT d={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT};
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES,.pNext=drm?&d:NULL};
    VkPhysicalDeviceProperties2 props={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};vkGetPhysicalDeviceProperties2(p,&props);
    VkPhysicalDeviceProperties *q=&props.properties;
    printf("DEVICE %s type=%u vendor=0x%x device=0x%x api=%u.%u.%u\n",q->deviceName,q->deviceType,q->vendorID,q->deviceID,VK_API_VERSION_MAJOR(q->apiVersion),VK_API_VERSION_MINOR(q->apiVersion),VK_API_VERSION_PATCH(q->apiVersion));
    printf("DRIVER name=%s info=%s id=%u\n",driver.driverName,driver.driverInfo,driver.driverID);
    REQUIRE(q->deviceType==VK_PHYSICAL_DEVICE_TYPE_CPU);REQUIRE(q->apiVersion>=VK_API_VERSION_1_3);
    if(drm)printf("DRM_NODES primary=%u %" PRId64 ":%" PRId64 " render=%u %" PRId64 ":%" PRId64 "\n",d.hasPrimary,d.primaryMajor,d.primaryMinor,d.hasRender,d.renderMajor,d.renderMinor);
    else printf("DRM_NODES extension-not-advertised, NOT_QUERIED\n");
    VkPhysicalDeviceVulkan13Features f13={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES};
    VkPhysicalDeviceVulkan12Features f12={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,.pNext=&f13};
    VkPhysicalDeviceFeatures2 f={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&f12};vkGetPhysicalDeviceFeatures2(p,&f);
    printf("FEATURES timelineSemaphore=%u synchronization2=%u dynamicRendering=%u\n",f12.timelineSemaphore,f13.synchronization2,f13.dynamicRendering);REQUIRE(f12.timelineSemaphore&&f13.synchronization2&&f13.dynamicRendering);
    vkGetPhysicalDeviceQueueFamilyProperties(p,&n,NULL);VkQueueFamilyProperties *queues=calloc(n,sizeof(*queues));REQUIRE(queues);vkGetPhysicalDeviceQueueFamilyProperties(p,&n,queues);
    for(uint32_t i=0;i<n;++i)printf("QUEUE %u flags=0x%x count=%u\n",i,queues[i].queueFlags,queues[i].queueCount);
    free(queues);
    if(memfd) external_buffer(p,"OPAQUE_FD",VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT);else printf("EXTERNAL_MEMORY OPAQUE_FD extension-not-advertised, NOT_QUERIED\n");
    if(dma&&memfd) external_buffer(p,"DMA_BUF",VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT);else printf("EXTERNAL_MEMORY DMA_BUF extension-not-advertised, NOT_QUERIED\n");
    if(semfd){external_sync(p,"OPAQUE_FD",VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT);external_sync(p,"SYNC_FD",VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT);}else printf("EXTERNAL_SEMAPHORE FD extension-not-advertised, NOT_QUERIED\n");
    if(fencefd){external_fence(p,"OPAQUE_FD",VK_EXTERNAL_FENCE_HANDLE_TYPE_OPAQUE_FD_BIT);external_fence(p,"SYNC_FD",VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT);}else printf("EXTERNAL_FENCE FD extension-not-advertised, NOT_QUERIED\n");
    format_probe(p,VK_FORMAT_B8G8R8A8_UNORM,"BGRA8_UNORM",mod,dma&&memfd,memfd);
    format_probe(p,VK_FORMAT_R8G8B8A8_UNORM,"RGBA8_UNORM",mod,dma&&memfd,memfd);
    format_probe(p,VK_FORMAT_A2B10G10R10_UNORM_PACK32,"A2B10G10R10_UNORM",mod,dma&&memfd,memfd);
    printf("VALIDATION_ERRORS %u\n",errors);destroy(instance,messenger,NULL);vkDestroyInstance(instance,NULL);REQUIRE(errors==0);puts("CAPABILITIES_PASS real isolated CPU Vulkan; no KMS qualification");return 0;
}
