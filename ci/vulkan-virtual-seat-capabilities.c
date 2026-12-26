// SPDX-License-Identifier: BSD-3-Clause
/* Query-only guest diagnostic: not a native renderer, no DRM open/master/KMS. */
#include <vulkan/vulkan.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>

#define REQUIRE(x) do { if (!(x)) { fprintf(stderr, "capability probe requires %s\n", #x); exit(1); } } while (0)
#define CHECK(x) REQUIRE((x) == VK_SUCCESS)
#define MAX_DEVICES 64u
#define MAX_EXTENSIONS 4096u
#define MAX_MODIFIERS 1024u

static int has_extension(const VkExtensionProperties *extensions, uint32_t count, const char *name) {
    for (uint32_t i = 0; i < count; ++i)
        if (!strcmp(extensions[i].extensionName, name)) return 1;
    return 0;
}
static VkResult image_query(VkPhysicalDevice device, VkFormat format, uint64_t modifier,
                            VkImageUsageFlags usage, VkExternalMemoryProperties *memory) {
    VkPhysicalDeviceImageDrmFormatModifierInfoEXT mod = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
        .drmFormatModifier=modifier, .sharingMode=VK_SHARING_MODE_EXCLUSIVE};
    VkPhysicalDeviceExternalImageFormatInfo external={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
        .pNext=&mod,.handleType=VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    VkPhysicalDeviceImageFormatInfo2 info={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
        .pNext=&external,.format=format,.type=VK_IMAGE_TYPE_2D,.tiling=VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,.usage=usage};
    VkExternalImageFormatProperties properties={.sType=VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
    VkImageFormatProperties2 result={.sType=VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2,.pNext=&properties};
    VkResult status=vkGetPhysicalDeviceImageFormatProperties2(device,&info,&result);
    if(status==VK_SUCCESS)*memory=properties.externalMemoryProperties;
    else REQUIRE(status==VK_ERROR_FORMAT_NOT_SUPPORTED);
    return status;
}
/* These are Vulkan candidates, not a KMS primary-plane modifier intersection
 * or a successful export/import/AddFB2. Actual production setup is authority. */
static unsigned modifier_probe(VkPhysicalDevice device, VkFormat format) {
    VkDrmFormatModifierPropertiesListEXT list={.sType=VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT};
    VkFormatProperties2 props={.sType=VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2,.pNext=&list};
    vkGetPhysicalDeviceFormatProperties2(device,format,&props);
    REQUIRE(list.drmFormatModifierCount<=MAX_MODIFIERS);
    const uint32_t n=list.drmFormatModifierCount;
    printf("MODIFIER_FORMAT format=%d count=%u\n",format,n);
    if(!n)return 0;
    VkDrmFormatModifierPropertiesEXT *entries=calloc(n,sizeof(*entries)); REQUIRE(entries);
    list.pDrmFormatModifierProperties=entries;
    vkGetPhysicalDeviceFormatProperties2(device,format,&props);
    REQUIRE(list.drmFormatModifierCount<=n);
    unsigned candidates=0;
    for(uint32_t i=0;i<list.drmFormatModifierCount;++i){
        const VkDrmFormatModifierPropertiesEXT *m=&entries[i];
        const VkFormatFeatureFlags scanout=VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT|VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BLEND_BIT|
            VK_FORMAT_FEATURE_TRANSFER_SRC_BIT|VK_FORMAT_FEATURE_BLIT_SRC_BIT|VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT;
        const VkFormatFeatureFlags sampled=VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT|VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT;
        VkExternalMemoryProperties target={0}, source={0};
        VkResult rt=image_query(device,format,m->drmFormatModifier,VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT,&target);
        VkResult rs=image_query(device,format,m->drmFormatModifier,VK_IMAGE_USAGE_SAMPLED_BIT,&source);
        int exportable=rt==VK_SUCCESS && (target.externalMemoryFeatures&VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT)!=0 &&
            (target.compatibleHandleTypes&VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT)!=0;
        int importable=rs==VK_SUCCESS && (source.externalMemoryFeatures&VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT)!=0 &&
            (source.compatibleHandleTypes&VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT)!=0;
        int candidate=m->drmFormatModifierPlaneCount==1 && (m->drmFormatModifierTilingFeatures&scanout)==scanout &&
            (m->drmFormatModifierTilingFeatures&sampled)==sampled && importable && exportable;
        printf("MODIFIER format=%d modifier=%016" PRIx64 " planes=%u features=0x%x sampled_import=%d target_export=%d joint_candidate=%d\n",
            format,m->drmFormatModifier,m->drmFormatModifierPlaneCount,m->drmFormatModifierTilingFeatures,importable,exportable,candidate);
        candidates+=(unsigned)candidate;
    }
    free(entries);return candidates;
}
int main(int argc,char **argv) {
    struct stat card={0};int have_card=0;
    REQUIRE(argc==1 || argc==3);
    if(argc==3){
        REQUIRE(!strcmp(argv[1],"--card"));
        REQUIRE(!strncmp(argv[2],"/dev/dri/card",13));
        const char *number=argv[2]+13;REQUIRE(*number && strspn(number,"0123456789")==strlen(number));
        REQUIRE(stat(argv[2],&card)==0 && S_ISCHR(card.st_mode));have_card=1;
        printf("DRM_CARD %s major=%u minor=%u (stat only)\n",argv[2],major(card.st_rdev),minor(card.st_rdev));
    } else puts("DRM_CARD none supplied (capability-only)");
    uint32_t loader=0;CHECK(vkEnumerateInstanceVersion(&loader));REQUIRE(loader>=VK_API_VERSION_1_3);
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.pApplicationName="Lawn virtual seat query",.apiVersion=VK_API_VERSION_1_3};
    VkInstanceCreateInfo ci={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app};
    VkInstance instance=VK_NULL_HANDLE;CHECK(vkCreateInstance(&ci,NULL,&instance));
    VkPhysicalDevice devices[MAX_DEVICES];uint32_t count=0;CHECK(vkEnumeratePhysicalDevices(instance,&count,NULL));
    REQUIRE(count>0 && count<=MAX_DEVICES);CHECK(vkEnumeratePhysicalDevices(instance,&count,devices));
    const char *required[]={VK_EXT_PHYSICAL_DEVICE_DRM_EXTENSION_NAME,VK_EXT_IMAGE_DRM_FORMAT_MODIFIER_EXTENSION_NAME,
        VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME,VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME,
        VK_EXT_QUEUE_FAMILY_FOREIGN_EXTENSION_NAME,VK_KHR_EXTERNAL_SEMAPHORE_FD_EXTENSION_NAME};
    unsigned matches=0,candidates=0;
    for(uint32_t i=0;i<count;++i){
        VkPhysicalDevice d=devices[i];uint32_t ec=0;CHECK(vkEnumerateDeviceExtensionProperties(d,NULL,&ec,NULL));REQUIRE(ec<=MAX_EXTENSIONS);
        VkExtensionProperties *ext=calloc(ec?ec:1,sizeof(*ext));REQUIRE(ext);CHECK(vkEnumerateDeviceExtensionProperties(d,NULL,&ec,ext));
        int all=1;for(unsigned j=0;j<sizeof(required)/sizeof(required[0]);++j){int present=has_extension(ext,ec,required[j]);all&=present;printf("DEVICE %u EXT %s=%d\n",i,required[j],present);}
        int has_drm=has_extension(ext,ec,required[0]),has_mod=has_extension(ext,ec,required[1]),has_dma=has_extension(ext,ec,required[2]);
        VkPhysicalDeviceDrmPropertiesEXT drm={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT};
        VkPhysicalDeviceProperties2 props={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=has_drm?&drm:NULL};
        vkGetPhysicalDeviceProperties2(d,&props);
        int same=have_card&&has_drm&&((drm.hasPrimary&&drm.primaryMajor==(int64_t)major(card.st_rdev)&&drm.primaryMinor==(int64_t)minor(card.st_rdev))||
            (drm.hasRender&&drm.renderMajor==(int64_t)major(card.st_rdev)&&drm.renderMinor==(int64_t)minor(card.st_rdev)));
        matches+=(unsigned)same;
        printf("DEVICE %u name=%s type=%d api=%u.%u.%u drm_primary=%u:%" PRId64 ":%" PRId64 " drm_render=%u:%" PRId64 ":%" PRId64 " matches_card=%d\n",i,props.properties.deviceName,props.properties.deviceType,VK_API_VERSION_MAJOR(props.properties.apiVersion),VK_API_VERSION_MINOR(props.properties.apiVersion),VK_API_VERSION_PATCH(props.properties.apiVersion),drm.hasPrimary,drm.primaryMajor,drm.primaryMinor,drm.hasRender,drm.renderMajor,drm.renderMinor,same);
        VkPhysicalDeviceVulkan13Features v13={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES};
        VkPhysicalDeviceFeatures2 feature={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=props.properties.apiVersion>=VK_API_VERSION_1_3?&v13:NULL};
        vkGetPhysicalDeviceFeatures2(d,&feature);
        VkPhysicalDeviceExternalSemaphoreInfo si={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO,.handleType=VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT};
        VkExternalSemaphoreProperties sp={.sType=VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES};
        vkGetPhysicalDeviceExternalSemaphoreProperties(d,&si,&sp);
        int sync=(sp.externalSemaphoreFeatures&(VK_EXTERNAL_SEMAPHORE_FEATURE_IMPORTABLE_BIT|VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT))==(VK_EXTERNAL_SEMAPHORE_FEATURE_IMPORTABLE_BIT|VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT) &&
            (sp.compatibleHandleTypes&VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT)!=0;
        uint32_t q=0;vkGetPhysicalDeviceQueueFamilyProperties(d,&q,NULL);REQUIRE(q>0&&q<=MAX_EXTENSIONS);
        VkQueueFamilyProperties *qp=calloc(q,sizeof(*qp));REQUIRE(qp);vkGetPhysicalDeviceQueueFamilyProperties(d,&q,qp);
        int graphics=0;for(uint32_t k=0;k<q;++k)graphics|=qp[k].queueCount>0&&(qp[k].queueFlags&VK_QUEUE_GRAPHICS_BIT)!=0;free(qp);
        unsigned pairs=0;if(has_mod&&has_dma){pairs+=modifier_probe(d,VK_FORMAT_B8G8R8A8_UNORM);pairs+=modifier_probe(d,VK_FORMAT_R8G8B8A8_UNORM);}
        int candidate=same&&all&&v13.dynamicRendering&&v13.synchronization2&&graphics&&sync&&pairs>0;
        candidates+=(unsigned)candidate;
        printf("DEVICE %u graphics=%d dynamic_rendering=%u synchronization2=%u sync_fd_import=%d sync_fd_export=%d modifier_joint_candidates=%u native_driver_candidate=%d\n",i,graphics,v13.dynamicRendering,v13.synchronization2,!!(sp.externalSemaphoreFeatures&VK_EXTERNAL_SEMAPHORE_FEATURE_IMPORTABLE_BIT),!!(sp.externalSemaphoreFeatures&VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT),pairs,candidate);
        free(ext);
    }
    printf("DRM_MATCH_COUNT=%u\nNATIVE_DRIVER_CANDIDATE_COUNT=%u\n",matches,candidates);
    puts("CAPABILITY_QUERY_COMPLETE (no device open, native KMS or physical presentation proof)");
    vkDestroyInstance(instance,NULL);return 0;
}
