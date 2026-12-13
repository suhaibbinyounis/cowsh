#include <Hypervisor/Hypervisor.h>
#include <string.h>

hv_return_t cowsh_hv_get_simd_fp_reg(
    hv_vcpu_t vcpu,
    hv_simd_fp_reg_t reg,
    uint8_t out[16]
) {
    hv_simd_fp_uchar16_t val = {0};
    hv_return_t ret = hv_vcpu_get_simd_fp_reg(vcpu, reg, &val);
    if (ret == HV_SUCCESS) {
        memcpy(out, &val, 16);
    }
    return ret;
}

hv_return_t cowsh_hv_set_simd_fp_reg(
    hv_vcpu_t vcpu,
    hv_simd_fp_reg_t reg,
    const uint8_t in[16]
) {
    hv_simd_fp_uchar16_t val;
    memcpy(&val, in, 16);
    return hv_vcpu_set_simd_fp_reg(vcpu, reg, val);
}
