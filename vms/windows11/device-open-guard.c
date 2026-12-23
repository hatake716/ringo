#include <bpf/bpf.h>
#include <bpf/libbpf.h>
#include <errno.h>
#include <stdint.h>

/* Return an unpinned BPF link fd. Closing the fd (including on process
 * exit) lifts only this restriction. All pre-existing policies stay in place. */
int guard_device_opens(int cgroup_fd, const uint64_t *keys, size_t count)
{
    struct bpf_object *obj = bpf_object__open_file(GUARD_OBJECT, NULL);
    if (!obj)
        return -errno;
    int result = bpf_object__load(obj);
    if (result < 0)
        goto out;

    int map_fd = bpf_object__find_map_fd_by_name(obj, "blocked_devices");
    if (map_fd < 0) {
        result = map_fd;
        goto out;
    }
    const uint8_t value = 1;
    for (size_t i = 0; i < count; i++) {
        result = bpf_map_update_elem(map_fd, &keys[i], &value, BPF_ANY);
        if (result < 0)
            goto out;
    }
    struct bpf_program *prog = bpf_object__find_program_by_name(obj, "deny_device_open");
    if (!prog) {
        result = -ENOENT;
        goto out;
    }
    result = bpf_link_create(bpf_program__fd(prog), cgroup_fd, BPF_CGROUP_DEVICE, NULL);
out:
    bpf_object__close(obj);
    return result;
}
