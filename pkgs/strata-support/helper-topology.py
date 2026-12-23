"""Keep explicit helper expert caches from acquiring an implicit layer split."""


def install(namespace):
    if namespace.get("_strata_helper_topology"):
        return

    original = namespace.get("layer_split_of")
    gpu_list = namespace.get("gpu_list")
    user_args = namespace.get("user_args")
    merge = getattr(user_args, "merge", None)
    groups = getattr(user_args, "groups", None)
    if not all(callable(value) for value in (original, gpu_list, merge, groups)):
        raise RuntimeError("Strata helper topology integration needs GPU and argument helpers")

    def effective_args(cfg):
        return merge(cfg.get("args", []), cfg.get("user_args", []))

    def helper_expert_caches_of(cfg):
        values = {group[0]: group[1] for group in groups(effective_args(cfg)) if len(group) > 1}
        for flag in ("--expert-cache-device1", "--expert-cache-device2", "--expert-cache-device3"):
            value = values.get(flag, "0")
            if value == "auto" or (value.isdigit() and int(value) > 0):
                return True
        return False

    def layer_split_of(cfg):
        args = effective_args(cfg)
        if len(gpu_list(cfg)) < 2 or "--peer-device" in args:
            return False
        # A split can deliberately leave another visible GPU for helper experts.
        if "--layer-split" in args:
            return True
        if helper_expert_caches_of(cfg):
            return False
        return original({**cfg, "args": args})

    namespace["helper_expert_caches_of"] = helper_expert_caches_of
    namespace["layer_split_of"] = layer_split_of
    namespace["_strata_helper_topology"] = True
