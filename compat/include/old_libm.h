// The first versions of these functions, so a build on a new glibc still loads on glibc 2.38.
#pragma once
#if defined(__x86_64__) && defined(__GLIBC__)
__asm__(".symver sqrtf,sqrtf@GLIBC_2.2.5");
__asm__(".symver asinf,asinf@GLIBC_2.2.5");
__asm__(".symver acosf,acosf@GLIBC_2.2.5");
__asm__(".symver atan2f,atan2f@GLIBC_2.2.5");
__asm__(".symver remainder,remainder@GLIBC_2.2.5");
#endif
