/* While the ASRock is being detached, reject new opens through any device
 * node for these major/minor pairs, including private nodes inside Docker. */
#include <linux/bpf.h>
#include <bpf/bpf_helpers.h>

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 64);
    __type(key, __u64);
    __type(value, __u8);
} blocked_devices SEC(".maps");

SEC("cgroup/dev")
int deny_device_open(struct bpf_cgroup_dev_ctx *ctx)
{
    if ((ctx->access_type & 0xffff) != BPF_DEVCG_DEV_CHAR)
        return 1;
    __u64 key = ((__u64)ctx->major << 32) | ctx->minor;
    return bpf_map_lookup_elem(&blocked_devices, &key) == 0;
}

char LICENSE[] SEC("license") = "GPL";
