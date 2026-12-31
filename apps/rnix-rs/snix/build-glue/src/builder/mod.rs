//! This module contains glue code translating from
//! [nix_compat::derivation::Derivation] to [snix_build::buildservice::BuildRequest].

use std::collections::{BTreeMap, BTreeSet, HashSet};

use nix_compat::derivation::{OutputName, UnverifiedDerivation};
use nix_compat::store_path::hash_placeholder;
use nix_compat::{nixbase32, store_path::StorePath};
use snix_build::buildservice::{BuildConstraints, BuildRequest, Output};
use snix_castore::Node;
use snix_store::path_info::{PathInfo, PathMetadata};

pub mod attrs;
pub mod opts;

/// Takes a [`UnverifiedDerivation`] and turns it into a [`BuildRequest`].
///
/// **NOTE:** This takes a [`UnverifiedDerivation`] and not a [`nix_compat::derivation::Derivation`] because we want
/// to support the `BuildDerivation` daemon operation. And that operation sends a modified derivation
/// where `input_derivations` have been converted to output store paths and moved to `input_sources`
/// which can therefore not be verified.
pub fn derivation_into_build_request<D: Into<UnverifiedDerivation>>(
    derivation: D,
    inputs: &BTreeMap<StorePath, PathInfo>,
) -> std::io::Result<BuildRequest> {
    let meta_inputs: BTreeMap<StorePath, PathMetadata> = inputs
        .iter()
        .map(|(sp, pi)| (sp.clone(), pi.metadata()))
        .collect();
    let node_inputs: BTreeMap<StorePath, Node> = inputs
        .iter()
        .map(|(sp, pi)| (sp.clone(), pi.node.clone()))
        .collect();
    let (req, _opts) = derivation_into_build_request_from_metadata(
        derivation,
        &meta_inputs,
        Some(&node_inputs),
        &attrs::BuilderConfig::default(),
    )?;
    Ok(req)
}

/// Converts a derivation into a [`BuildRequest`] together with its parsed [`opts::DerivationOptions`],
/// using lightweight [`PathMetadata`] (and optional castore `Node`s when not using a local store).
pub(crate) fn derivation_into_build_request_from_metadata<D: Into<UnverifiedDerivation>>(
    derivation: D,
    inputs: &BTreeMap<StorePath, PathMetadata>,
    input_nodes: Option<&BTreeMap<StorePath, Node>>,
    config: &attrs::BuilderConfig,
) -> std::io::Result<(BuildRequest, opts::DerivationOptions)> {
    let derivation = derivation.into();

    // produce command_args, which is builder and arguments in a Vec, replacing any placeholders.
    let command_args: Vec<String> = Vec::from_iter(
        std::iter::once(derivation.command())
            .chain(derivation.arguments().iter().map(|a| a.as_str()))
            .map(|s| replace_placeholders(s, derivation.outputs())),
    );

    let (environment_vars, additional_files, drv_opts) =
        attrs::build_env_and_options(&derivation, inputs, config)?;

    // Produce constraints.
    let mut constraints = HashSet::from([
        BuildConstraints::System(derivation.system().to_owned()),
        BuildConstraints::ProvideBinSh,
    ]);

    if derivation.outputs().is_fixed() {
        constraints.insert(BuildConstraints::NetworkAccess);
    }

    if drv_opts.required_system_features.contains("kvm") {
        constraints.insert(BuildConstraints::AvailableReadOnlyPath("/dev/kvm".into()));
    }
    if drv_opts.required_system_features.contains("rocm-gpu") {
        constraints.insert(BuildConstraints::AvailableReadOnlyPath("/dev/kfd".into()));
        constraints.insert(BuildConstraints::AvailableReadOnlyPath("/dev/dri".into()));
        constraints.insert(BuildConstraints::AvailableReadOnlyPath("/sys".into()));
    }

    let (build_inputs, local_input_names) = if let Some(nodes) = input_nodes {
        let map = nodes
            .iter()
            .map(|(path, node)| {
                (
                    path.to_string()
                        .as_str()
                        .try_into()
                        .expect("Snix bug: unable to convert store path basename to PathComponent"),
                    node.clone(),
                )
            })
            .collect();
        (map, BTreeSet::new())
    } else {
        let local_names = inputs
            .keys()
            .map(|path| {
                path.to_string()
                    .as_str()
                    .try_into()
                    .expect("Snix bug: unable to convert store path basename to PathComponent")
            })
            .collect();
        (BTreeMap::new(), local_names)
    };

    let req = BuildRequest {
        command_args,

        outputs: derivation
            .outputs()
            .iter()
            .map(|(output, path)| Output {
                path: path.to_absolute_path()[1..].to_owned(),
                refscan_needles: if drv_opts.should_discard_output(output) {
                    vec![]
                } else {
                    // Importantly, this must match the order of get_refscan_needles, since users may use that
                    // function to map back from the found needles to a store path
                    derivation
                        .outputs()
                        .store_paths()
                        .map(|path| nixbase32::encode(path.digest()))
                        .chain(inputs.keys().map(|path| nixbase32::encode(path.digest())))
                        .collect()
                },
            })
            .collect(),

        environment_vars,
        inputs: build_inputs,
        local_input_names,
        inputs_dir: nix_compat::store_path::current_store_dir()
            .trim_start_matches('/')
            .into(),
        constraints,
        working_dir: "build".into(),
        scratch_paths: vec![
            "build".into(),
            // This is in here because Nix allows you to do
            // `pkgs.runCommand "foo" {} "mkdir -p $out;touch /nix/store/aaaa"`
            // (throwing away the /nix/store/aaaa post-build),
            // not because it's a sane thing to do.
            // FUTUREWORK: check if nothing exploits this.
            nix_compat::store_path::current_store_dir()
                .trim_start_matches('/')
                .into(),
        ],
        additional_files,
    };

    Ok((req, drv_opts))
}

/// Replace all references to `placeholder outputName` inside the derivation
fn replace_placeholders<'i, I>(s: &str, outputs: I) -> String
where
    I: IntoIterator<Item = (&'i OutputName, &'i StorePath)>,
{
    let mut s = s.to_owned();
    for (out_name, path) in outputs {
        let placeholder = hash_placeholder(out_name.as_str());
        s = s.replace(&placeholder, &path.to_absolute_path());
    }
    s
}

#[cfg(test)]
mod test {
    use bytes::Bytes;
    use nix_compat::derivation::UnverifiedDerivation;
    use nix_compat::nixbase32;
    use nix_compat::store_path::{StorePath, StorePathName, hash_placeholder};
    use pretty_assertions::assert_eq;
    use snix_castore::fixtures::DUMMY_DIGEST;
    use snix_castore::{Node, PathComponent};
    use snix_store::path_info::PathInfo;
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    use std::sync::LazyLock;

    use snix_build::buildservice::{
        AdditionalFile, BuildConstraints, BuildRequest, EnvVar, Output,
    };

    use crate::builder::attrs::NIX_ENVIRONMENT_VARS;
    use crate::known_paths::KnownPaths;

    use super::derivation_into_build_request;

    static INPUT_NODE_FOO_NAME: LazyLock<Bytes> =
        LazyLock::new(|| "mp57d33657rf34lzvlbpfa1gjfv5gmpg-bar".into());

    static INPUT_NODE_FOO: LazyLock<Node> = LazyLock::new(|| Node::Directory {
        digest: *DUMMY_DIGEST,
        size: 42,
    });

    static INPUT_PATH_INFO_FOO: LazyLock<PathInfo> = LazyLock::new(|| PathInfo {
        store_path: StorePath::from_bytes(&INPUT_NODE_FOO_NAME).unwrap(),
        node: INPUT_NODE_FOO.clone(),
        references: vec![],
        nar_size: 42,
        nar_sha256: [0; 32],
        signatures: vec![],
        deriver: None,
        ca: None,
    });

    #[test]
    fn test_derivation_to_build_request() {
        let aterm_bytes =
            include_bytes!("../../test-data/ch49594n9avinrf8ip0aslidkc4lxkqv-foo.drv");

        let dep_drv_bytes =
            include_bytes!("../../test-data/ss2p4wmxijn652haqyd7dckxwl4c7hxx-bar.drv");

        let derivation1 =
            UnverifiedDerivation::from_aterm_bytes(aterm_bytes).expect("drv1 must parse");
        let derivation2 =
            UnverifiedDerivation::from_aterm_bytes(dep_drv_bytes).expect("drv2 must parse");

        let mut known_paths = KnownPaths::default();

        known_paths
            .add_derivation(
                StorePathName::from_str("bar").expect("valid drv_name"),
                derivation2.into_parts().0,
            )
            .expect("must succeed");
        known_paths
            .add_derivation(
                StorePathName::from_str("foo").expect("valid drv_name"),
                derivation1.clone().into_parts().0,
            )
            .expect("must succeed");

        let build_request = derivation_into_build_request(
            derivation1.clone(),
            &BTreeMap::from([(
                StorePath::from_bytes(&INPUT_NODE_FOO_NAME.clone()).unwrap(),
                INPUT_PATH_INFO_FOO.clone(),
            )]),
        )
        .expect("must succeed");

        let mut expected_environment_vars = BTreeMap::from_iter(NIX_ENVIRONMENT_VARS);
        expected_environment_vars.extend([
            ("bar", "/nix/store/mp57d33657rf34lzvlbpfa1gjfv5gmpg-bar"),
            ("builder", ":"),
            ("name", "foo"),
            ("out", "/nix/store/fhaj6gmwns62s6ypkcldbaj2ybvkhx3p-foo"),
            ("system", ":"),
        ]);

        assert_eq!(
            BuildRequest {
                command_args: vec![":".into()],
                outputs: vec![Output {
                    path: "nix/store/fhaj6gmwns62s6ypkcldbaj2ybvkhx3p-foo".into(),
                    refscan_needles: vec![
                        "fhaj6gmwns62s6ypkcldbaj2ybvkhx3p".into(),
                        "mp57d33657rf34lzvlbpfa1gjfv5gmpg".into()
                    ],
                }],
                environment_vars: Vec::from_iter(expected_environment_vars.into_iter().map(
                    |(k, v)| EnvVar {
                        key: k.into(),
                        value: v.into(),
                    }
                )),
                inputs: BTreeMap::from([(
                    PathComponent::try_from(INPUT_NODE_FOO_NAME.clone()).unwrap(),
                    INPUT_NODE_FOO.clone()
                )]),
                local_input_names: BTreeSet::new(),
                inputs_dir: "nix/store".into(),
                constraints: HashSet::from([
                    BuildConstraints::System(derivation1.system().to_owned()),
                    BuildConstraints::ProvideBinSh
                ]),
                additional_files: vec![],
                working_dir: "build".into(),
                scratch_paths: vec!["build".into(), "nix/store".into()],
            },
            build_request
        );
    }

    #[test]
    fn test_drv_with_placeholders_to_build_request() {
        let aterm_bytes = include_bytes!(
            "../../test-data/18m7y1d025lqgrzx8ypnhjbvq23z2kda-with-placeholders.drv"
        );
        let derivation = UnverifiedDerivation::from_aterm_bytes(aterm_bytes).expect("must parse");

        let mut expected_environment_vars: BTreeMap<&str, String> =
            BTreeMap::from_iter(NIX_ENVIRONMENT_VARS.map(|(k, v)| (k, v.to_owned())));

        expected_environment_vars.extend([
            (
                "FOO",
                "/nix/store/dgapb8kh5gis4w7hzfl5725sx5gam0nz-with-placeholders".to_owned(),
            ),
            (
                "BAR",
                // Non existent output placeholders should not get replaced.
                hash_placeholder("non-existent"),
            ),
            ("builder", "/bin/sh".to_owned()),
            ("name", "with-placeholders".to_owned()),
            (
                "out",
                "/nix/store/dgapb8kh5gis4w7hzfl5725sx5gam0nz-with-placeholders".to_owned(),
            ),
            ("system", "x86_64-linux".to_owned()),
        ]);

        let exp_build_request = BuildRequest {
            command_args: vec![
                "/bin/sh".into(),
                "-c".into(),
                "/nix/store/dgapb8kh5gis4w7hzfl5725sx5gam0nz-with-placeholders".into(),
                // Non existent output placeholders should not get replaced.
                hash_placeholder("non-existent"),
            ],
            outputs: vec![Output {
                path: "nix/store/dgapb8kh5gis4w7hzfl5725sx5gam0nz-with-placeholders".into(),
                refscan_needles: vec!["dgapb8kh5gis4w7hzfl5725sx5gam0nz".into()],
            }],
            environment_vars: Vec::from_iter(expected_environment_vars.into_iter().map(
                |(k, v)| EnvVar {
                    key: k.into(),
                    value: v.into(),
                },
            )),
            inputs: BTreeMap::new(),
            local_input_names: BTreeSet::new(),
            inputs_dir: "nix/store".into(),
            constraints: HashSet::from([
                BuildConstraints::System(derivation.system().to_owned()),
                BuildConstraints::ProvideBinSh,
            ]),
            additional_files: vec![],
            working_dir: "build".into(),
            scratch_paths: vec!["build".into(), "nix/store".into()],
        };

        assert_eq!(
            exp_build_request,
            derivation_into_build_request(derivation.clone(), &BTreeMap::from([]))
                .expect("must succeed"),
        );
    }

    #[test]
    fn test_fod_to_build_request() {
        let aterm_bytes =
            include_bytes!("../../test-data/0hm2f1psjpcwg8fijsmr4wwxrx59s092-bar.drv");

        let derivation = UnverifiedDerivation::from_aterm_bytes(aterm_bytes).expect("must parse");

        let mut expected_environment_vars = BTreeMap::from_iter(NIX_ENVIRONMENT_VARS);
        expected_environment_vars.extend([
            ("builder", ":"),
            ("name", "bar"),
            ("out", "/nix/store/4q0pg5zpfmznxscq3avycvf9xdvx50n3-bar"),
            (
                "outputHash",
                "08813cbee9903c62be4c5027726a418a300da4500b2d369d3af9286f4815ceba",
            ),
            ("outputHashAlgo", "sha256"),
            ("outputHashMode", "recursive"),
            ("system", ":"),
        ]);

        let exp_build_request = BuildRequest {
            command_args: vec![":".to_string()],
            outputs: vec![Output {
                path: "nix/store/4q0pg5zpfmznxscq3avycvf9xdvx50n3-bar".into(),
                refscan_needles: vec!["4q0pg5zpfmznxscq3avycvf9xdvx50n3".into()],
            }],
            environment_vars: Vec::from_iter(expected_environment_vars.into_iter().map(
                |(k, v)| EnvVar {
                    key: k.into(),
                    value: v.into(),
                },
            )),
            inputs: BTreeMap::new(),
            local_input_names: BTreeSet::new(),
            inputs_dir: "nix/store".into(),
            constraints: HashSet::from([
                BuildConstraints::System(derivation.system().to_owned()),
                BuildConstraints::System(derivation.system().to_owned()),
                BuildConstraints::NetworkAccess,
                BuildConstraints::ProvideBinSh,
            ]),
            additional_files: vec![],
            working_dir: "build".into(),
            scratch_paths: vec!["build".into(), "nix/store".into()],
        };

        assert_eq!(
            exp_build_request,
            derivation_into_build_request(derivation, &BTreeMap::from([])).expect("must succeed")
        );
    }

    #[test]
    fn test_pass_as_file() {
        // (builtins.derivation { "name" = "foo"; passAsFile = ["bar" "baz"]; bar = "baz"; baz = "bar"; system = ":"; builder = ":";}).drvPath
        let aterm_bytes = r#"Derive([("out","/nix/store/pp17lwra2jkx8rha15qabg2q3wij72lj-foo","","")],[],[],":",":",[],[("bar","baz"),("baz","bar"),("builder",":"),("name","foo"),("out","/nix/store/pp17lwra2jkx8rha15qabg2q3wij72lj-foo"),("passAsFile","bar baz"),("system",":")])"#.as_bytes();

        let derivation = UnverifiedDerivation::from_aterm_bytes(aterm_bytes).expect("must parse");

        let mut expected_environment_vars = BTreeMap::from_iter(NIX_ENVIRONMENT_VARS);
        expected_environment_vars.extend([
            // Note how bar and baz are not present in the env anymore,
            // but replaced with barPath, bazPath respectively.
            (
                "barPath",
                "/build/.attr-1fcgpy7vc4ammr7s17j2xq88scswkgz23dqzc04g8sx5vcp2pppw",
            ),
            (
                "bazPath",
                "/build/.attr-15l04iksj1280dvhbzdq9ai3wlf8ac2188m9qv0gn81k9nba19ds",
            ),
            ("builder", ":"),
            ("name", "foo"),
            ("out", "/nix/store/pp17lwra2jkx8rha15qabg2q3wij72lj-foo"),
            // passAsFile stays around
            ("passAsFile", "bar baz"),
            ("system", ":"),
        ]);

        let exp_build_request = BuildRequest {
            command_args: vec![":".to_string()],
            outputs: vec![Output {
                path: "nix/store/pp17lwra2jkx8rha15qabg2q3wij72lj-foo".into(),
                refscan_needles: vec!["pp17lwra2jkx8rha15qabg2q3wij72lj".into()],
            }],
            environment_vars: Vec::from_iter(expected_environment_vars.into_iter().map(
                |(k, v)| EnvVar {
                    key: k.into(),
                    value: v.into(),
                },
            )),
            inputs: BTreeMap::new(),
            local_input_names: BTreeSet::new(),
            inputs_dir: "nix/store".into(),
            constraints: HashSet::from([
                BuildConstraints::System(derivation.system().to_owned()),
                BuildConstraints::ProvideBinSh,
            ]),
            additional_files: vec![
                // baz env
                AdditionalFile {
                    path: "build/.attr-15l04iksj1280dvhbzdq9ai3wlf8ac2188m9qv0gn81k9nba19ds".into(),
                    contents: "bar".into(),
                },
                // bar env
                AdditionalFile {
                    path: "build/.attr-1fcgpy7vc4ammr7s17j2xq88scswkgz23dqzc04g8sx5vcp2pppw".into(),
                    contents: "baz".into(),
                },
            ],
            working_dir: "build".into(),
            scratch_paths: vec!["build".into(), "nix/store".into()],
        };

        assert_eq!(
            exp_build_request,
            derivation_into_build_request(derivation, &BTreeMap::from([])).expect("must succeed")
        );
    }

    #[test]
    fn test_structured_attrs() {
        // (builtins.derivation { name = "script.sh"; system = builtins.currentSystem; PATH = lib.makeBinPath [pkgs.coreutils]; ""="bar"; k = {"bar" = true; b =1.0; c = false; d = true;}; l = 42; m = false; n = 1.1; builder="${bash}/bin/bash"; hello = placeholder "out"; args = ["-xc" "source \${NIX_ATTRS_SH_FILE:-/dev/null}; cat \${NIX_ATTRS_JSON_FILE:-/dev/null}; out=\${out:-\${outputs[out]}}; cat \${NIX_ATTRS_JSON_FILE:-/dev/null} >\$out; exit 0"];__structuredAttrs = true;})
        let aterm_bytes = r#"Derive([("out","/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh","","")],[("/nix/store/l6bi2ln3vlv6mkkw95bvh09pgy4d3xra-coreutils-9.10.drv",["out"]),("/nix/store/s9b1a2zhv6l7x8ady5vfbj5kg8rkvznx-bash-interactive-5.3p9.drv",["out"])],[],"x86_64-linux","/nix/store/sfvyavxai6qvzmv9p9x6mp4wwdz4v41m-bash-interactive-5.3p9/bin/bash",["-xc","source ${NIX_ATTRS_SH_FILE:-/dev/null}; cat ${NIX_ATTRS_JSON_FILE:-/dev/null}; out=${out:-${outputs[out]}}; cat ${NIX_ATTRS_JSON_FILE:-/dev/null} >$out; exit 0"],[("__json","{\"\":\"bar\",\"PATH\":\"/nix/store/74sind1d6vf2bfwd7yklg8chsvzqxmmq-coreutils-9.10/bin\",\"builder\":\"/nix/store/sfvyavxai6qvzmv9p9x6mp4wwdz4v41m-bash-interactive-5.3p9/bin/bash\",\"hello\":\"/1rz4g4znpzjwh1xymhjpm42vipw92pr73vdgl6xs1hycac8kf2n9\",\"k\":{\"b\":1.0,\"bar\":true,\"c\":false,\"d\":true},\"l\":42,\"m\":false,\"n\":1.1,\"name\":\"script.sh\",\"system\":\"x86_64-linux\"}"),("out","/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh")])"#.as_bytes();

        let derivation = UnverifiedDerivation::from_aterm_bytes(aterm_bytes).expect("must parse");

        let mut expected_environment_vars = BTreeMap::from_iter(NIX_ENVIRONMENT_VARS);
        expected_environment_vars.extend([
            ("NIX_ATTRS_JSON_FILE", "/build/.attrs.json"),
            ("NIX_ATTRS_SH_FILE", "/build/.attrs.sh"),
            // PATH is `/path-not-set`, all $PATH setup happens by sourcing of /build/.attrs.sh!
            // Compare with the build log from a structured attr build only calling env:
            // builtins.derivation { name = "script.sh"; system = builtins.currentSystem; PATH = lib.makeBinPath [pkgs.coreutils]; ""="bar"; k = {"bar" = true; b =1.0; c = false; d = true;}; l = 42; m = false; n = 1.1; builder="${coreutils}/bin/env"; __structuredAttrs = true;}
            // ```
            // HOME=/homeless-shelter
            // NIX_ATTRS_JSON_FILE=/build/.attrs.json
            // NIX_ATTRS_SH_FILE=/build/.attrs.sh
            // NIX_BUILD_CORES=0
            // NIX_BUILD_TOP=/build
            // NIX_LOG_FD=2
            // NIX_STORE=/nix/store
            // PATH=/path-not-set
            // PWD=/build
            // TEMP=/build
            // TEMPDIR=/build
            // TERM=xterm-256color
            // TMP=/build
            // TMPDIR=/build
            // ```
        ]);

        let exp_build_request =  BuildRequest {
                command_args: vec![
                    "/nix/store/sfvyavxai6qvzmv9p9x6mp4wwdz4v41m-bash-interactive-5.3p9/bin/bash".to_string(),
                    "-xc".to_string(),
                    r#"source ${NIX_ATTRS_SH_FILE:-/dev/null}; cat ${NIX_ATTRS_JSON_FILE:-/dev/null}; out=${out:-${outputs[out]}}; cat ${NIX_ATTRS_JSON_FILE:-/dev/null} >$out; exit 0"#.to_string()
                ],
                outputs: vec![Output {
                    path: "nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh".into(),
                    refscan_needles: vec!["knq92bscsfi5xzvhf8icj2kbwddkk5m4".into()],
                }],
                environment_vars: Vec::from_iter(expected_environment_vars.into_iter().map(
                    |(k, v)| EnvVar {
                        key: k.into(),
                        value: v.into(),
                    }
                )),
                inputs: BTreeMap::new(),
                local_input_names: BTreeSet::new(),
                inputs_dir: "nix/store".into(),
                constraints: HashSet::from([
                BuildConstraints::System(derivation.system().to_owned()),
                    BuildConstraints::ProvideBinSh,
                ]),
                additional_files: vec![
                    AdditionalFile {
                        path: "build/.attrs.json".into(),
                        contents: Bytes::from_static(br#"{"":"bar","PATH":"/nix/store/74sind1d6vf2bfwd7yklg8chsvzqxmmq-coreutils-9.10/bin","builder":"/nix/store/sfvyavxai6qvzmv9p9x6mp4wwdz4v41m-bash-interactive-5.3p9/bin/bash","hello":"/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh","k":{"b":1.0,"bar":true,"c":false,"d":true},"l":42,"m":false,"n":1.1,"name":"script.sh","outputs":{"out":"/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh"},"system":"x86_64-linux"}"#)
                    },
                    AdditionalFile {
                        path: "build/.attrs.sh".into(),
                        contents: Bytes::from_static(br#"declare PATH='/nix/store/74sind1d6vf2bfwd7yklg8chsvzqxmmq-coreutils-9.10/bin'
declare builder='/nix/store/sfvyavxai6qvzmv9p9x6mp4wwdz4v41m-bash-interactive-5.3p9/bin/bash'
declare hello='/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh'
declare -A k=(['b']=1 ['bar']=1 ['c']= ['d']=1 )
declare l=42
declare m=
declare name='script.sh'
declare -A outputs=(['out']='/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh' )
declare system='x86_64-linux'
"#)
                    }
                ],
                working_dir: "build".into(),
                scratch_paths: vec!["build".into(), "nix/store".into()],
            };

        assert_eq!(
            exp_build_request,
            derivation_into_build_request(derivation, &BTreeMap::from([])).expect("must succeed")
        );
    }

    #[test]
    fn test_unsafe_discard_references() {
        // (builtins.derivation { name = "script.sh"; system = builtins.currentSystem; PATH = lib.makeBinPath [pkgs.coreutils]; ""="bar"; k = {"bar" = true; b =1.0; c = false; d = true;}; l = 42; m = false; n = 1.1; builder="${bash}/bin/bash"; hello = placeholder "out"; args = ["-xc" "source \${NIX_ATTRS_SH_FILE:-/dev/null}; cat \${NIX_ATTRS_JSON_FILE:-/dev/null}; out=\${out:-\${outputs[out]}}; cat \${NIX_ATTRS_JSON_FILE:-/dev/null} >\$out; exit 0"];__structuredAttrs = true; unsafeDiscardReferences.dev = true; outputs = ["out" "dev"];})
        let aterm_bytes = r#"Derive([("dev","/nix/store/6036jbp9bw6x8dybzrjnfcygsw4kzwyf-script.sh-dev","",""),("out","/nix/store/b9bw8nprdz97nzpsnyn6mwj7lv6hajq1-script.sh","","")],[("/nix/store/m7bmd2qz1zcnk4k25y5cg6wbb3y9qwcb-coreutils-9.12.drv",["out"]),("/nix/store/mgicc2710bw3ffi1814yc82057fxka5d-bash-interactive-5.3p20.drv",["out"])],[],"x86_64-linux","/nix/store/kwyi4bq5s2qgwbhz6cs4gjy57c2zdxws-bash-interactive-5.3p20/bin/bash",["-xc","source ${NIX_ATTRS_SH_FILE:-/dev/null}; cat ${NIX_ATTRS_JSON_FILE:-/dev/null}; out=${out:-${outputs[out]}}; cat ${NIX_ATTRS_JSON_FILE:-/dev/null} >$out; exit 0"],[("__json","{\"\":\"bar\",\"PATH\":\"/nix/store/cb987zkxvsv0490753ilrvn5yk7ylgxi-coreutils-9.12/bin\",\"builder\":\"/nix/store/kwyi4bq5s2qgwbhz6cs4gjy57c2zdxws-bash-interactive-5.3p20/bin/bash\",\"hello\":\"/1rz4g4znpzjwh1xymhjpm42vipw92pr73vdgl6xs1hycac8kf2n9\",\"k\":{\"b\":1.0,\"bar\":true,\"c\":false,\"d\":true},\"l\":42,\"m\":false,\"n\":1.1,\"name\":\"script.sh\",\"outputs\":[\"out\",\"dev\"],\"system\":\"x86_64-linux\",\"unsafeDiscardReferences\":{\"dev\":true}}"),("dev","/nix/store/6036jbp9bw6x8dybzrjnfcygsw4kzwyf-script.sh-dev"),("out","/nix/store/b9bw8nprdz97nzpsnyn6mwj7lv6hajq1-script.sh")])"#.as_bytes();

        let derivation = UnverifiedDerivation::from_aterm_bytes(aterm_bytes).expect("must parse");

        let mut expected_environment_vars = BTreeMap::from_iter(NIX_ENVIRONMENT_VARS);
        expected_environment_vars.extend([
            ("NIX_ATTRS_JSON_FILE", "/build/.attrs.json"),
            ("NIX_ATTRS_SH_FILE", "/build/.attrs.sh"),
            // PATH is `/path-not-set`, all $PATH setup happens by sourcing of /build/.attrs.sh!
            // Compare with the build log from a structured attr build only calling env:
            // builtins.derivation { name = "script.sh"; system = builtins.currentSystem; PATH = lib.makeBinPath [pkgs.coreutils]; ""="bar"; k = {"bar" = true; b =1.0; c = false; d = true;}; l = 42; m = false; n = 1.1; builder="${coreutils}/bin/env"; __structuredAttrs = true;}
            // ```
            // HOME=/homeless-shelter
            // NIX_ATTRS_JSON_FILE=/build/.attrs.json
            // NIX_ATTRS_SH_FILE=/build/.attrs.sh
            // NIX_BUILD_CORES=0
            // NIX_BUILD_TOP=/build
            // NIX_LOG_FD=2
            // NIX_STORE=/nix/store
            // PATH=/path-not-set
            // PWD=/build
            // TEMP=/build
            // TEMPDIR=/build
            // TERM=xterm-256color
            // TMP=/build
            // TMPDIR=/build
            // ```
        ]);

        let exp_build_request =  BuildRequest {
                command_args: vec![
                    "/nix/store/kwyi4bq5s2qgwbhz6cs4gjy57c2zdxws-bash-interactive-5.3p20/bin/bash".to_string(),
                    "-xc".to_string(),
                    r#"source ${NIX_ATTRS_SH_FILE:-/dev/null}; cat ${NIX_ATTRS_JSON_FILE:-/dev/null}; out=${out:-${outputs[out]}}; cat ${NIX_ATTRS_JSON_FILE:-/dev/null} >$out; exit 0"#.to_string()
                ],
                outputs: vec![
                    Output {
                        path: "nix/store/6036jbp9bw6x8dybzrjnfcygsw4kzwyf-script.sh-dev".into(),
                        refscan_needles: vec![],
                    },
                    Output {
                        path: "nix/store/b9bw8nprdz97nzpsnyn6mwj7lv6hajq1-script.sh".into(),
                        refscan_needles: vec![
                            "6036jbp9bw6x8dybzrjnfcygsw4kzwyf".into(),
                            "b9bw8nprdz97nzpsnyn6mwj7lv6hajq1".into()
                        ],
                    },
                ],
                environment_vars: Vec::from_iter(expected_environment_vars.into_iter().map(
                    |(k, v)| EnvVar {
                        key: k.into(),
                        value: v.into(),
                    }
                )),
                inputs: BTreeMap::new(),
                local_input_names: BTreeSet::new(),
                inputs_dir: "nix/store".into(),
                constraints: HashSet::from([
                BuildConstraints::System(derivation.system().to_owned()),
                    BuildConstraints::ProvideBinSh,
                ]),
                additional_files: vec![
                    AdditionalFile {
                        path: "build/.attrs.json".into(),
                        contents: Bytes::from_static(br#"{"":"bar","PATH":"/nix/store/cb987zkxvsv0490753ilrvn5yk7ylgxi-coreutils-9.12/bin","builder":"/nix/store/kwyi4bq5s2qgwbhz6cs4gjy57c2zdxws-bash-interactive-5.3p20/bin/bash","hello":"/nix/store/b9bw8nprdz97nzpsnyn6mwj7lv6hajq1-script.sh","k":{"b":1.0,"bar":true,"c":false,"d":true},"l":42,"m":false,"n":1.1,"name":"script.sh","outputs":{"dev":"/nix/store/6036jbp9bw6x8dybzrjnfcygsw4kzwyf-script.sh-dev","out":"/nix/store/b9bw8nprdz97nzpsnyn6mwj7lv6hajq1-script.sh"},"system":"x86_64-linux","unsafeDiscardReferences":{"dev":true}}"#)
                    },
                    AdditionalFile {
                        path: "build/.attrs.sh".into(),
                        contents: Bytes::from_static(br#"declare PATH='/nix/store/cb987zkxvsv0490753ilrvn5yk7ylgxi-coreutils-9.12/bin'
declare builder='/nix/store/kwyi4bq5s2qgwbhz6cs4gjy57c2zdxws-bash-interactive-5.3p20/bin/bash'
declare hello='/nix/store/b9bw8nprdz97nzpsnyn6mwj7lv6hajq1-script.sh'
declare -A k=(['b']=1 ['bar']=1 ['c']= ['d']=1 )
declare l=42
declare m=
declare name='script.sh'
declare -A outputs=(['dev']='/nix/store/6036jbp9bw6x8dybzrjnfcygsw4kzwyf-script.sh-dev' ['out']='/nix/store/b9bw8nprdz97nzpsnyn6mwj7lv6hajq1-script.sh' )
declare system='x86_64-linux'
declare -A unsafeDiscardReferences=(['dev']=1 )
"#)
                    }
                ],
                working_dir: "build".into(),
                scratch_paths: vec!["build".into(), "nix/store".into()],
            };

        assert_eq!(
            exp_build_request,
            derivation_into_build_request(derivation, &BTreeMap::from([])).expect("must succeed")
        );
    }

    fn hello_closure_inputs() -> BTreeMap<StorePath, PathInfo> {
        let sp_libunistring =
            StorePath::from_bytes(b"7n0mbqydcipkpbxm24fab066lxk68aqk-libunistring-1.1").unwrap();
        let sp_hello =
            StorePath::from_bytes(b"dbghhbq1x39yxgkv3vkgfwbxrmw9nfzi-hello-2.12.1").unwrap();
        let sp_glibc =
            StorePath::from_bytes(b"ddwyrxif62r8n6xclvskjyy6szdhvj60-glibc-2.39-5").unwrap();
        let sp_libgcc =
            StorePath::from_bytes(b"rxganm4ibf31qngal3j3psp20mak37yy-xgcc-13.2.0-libgcc").unwrap();
        let sp_libidn2 =
            StorePath::from_bytes(b"s32cldbh9pfzd9z82izi12mdlrw0yf8q-libidn2-2.3.7").unwrap();

        BTreeMap::from([
            (
                sp_libunistring.clone(),
                PathInfo {
                    store_path: sp_libunistring.clone(),
                    node: INPUT_NODE_FOO.clone(),
                    references: vec![sp_libunistring.clone()],
                    nar_size: 1828984,
                    nar_sha256: nixbase32::decode_fixed(
                        "11vm2x1ajhzsrzw7lsyss51mmr3b6yll9wdjn51bh7liwkpc8ila",
                    )
                    .unwrap(),
                    signatures: vec![],
                    deriver: None,
                    ca: None,
                },
            ),
            (
                sp_hello.clone(),
                PathInfo {
                    store_path: sp_hello.clone(),
                    node: INPUT_NODE_FOO.clone(),
                    // Deliberately unsorted in Vec to verify references get sorted in StorePath order
                    references: vec![sp_glibc.clone(), sp_hello.clone()],
                    nar_size: 226560,
                    nar_sha256: nixbase32::decode_fixed(
                        "0alzbhjxdcsmr1pk7z0bdh46r2xpq3xs3k9y82bi4bx5pklcvw5x",
                    )
                    .unwrap(),
                    signatures: vec![],
                    deriver: None,
                    ca: None,
                },
            ),
            (
                sp_glibc.clone(),
                PathInfo {
                    store_path: sp_glibc.clone(),
                    node: INPUT_NODE_FOO.clone(),
                    references: vec![sp_glibc.clone(), sp_libgcc.clone(), sp_libidn2.clone()],
                    nar_size: 30119936,
                    nar_sha256: nixbase32::decode_fixed(
                        "1zw5p05fh0k836ybfxkskv8apcv2m3pm2wa6y90wqn5w5kjyj13c",
                    )
                    .unwrap(),
                    signatures: vec![],
                    deriver: None,
                    ca: None,
                },
            ),
            (
                sp_libgcc.clone(),
                PathInfo {
                    store_path: sp_libgcc.clone(),
                    node: INPUT_NODE_FOO.clone(),
                    references: vec![],
                    nar_size: 159560,
                    nar_sha256: nixbase32::decode_fixed(
                        "10q8iyvfmpfck3yiisnj1j8vp6lq3km17r26sr95zpdf9mgmk69s",
                    )
                    .unwrap(),
                    signatures: vec![],
                    deriver: None,
                    ca: None,
                },
            ),
            (
                sp_libidn2.clone(),
                PathInfo {
                    store_path: sp_libidn2.clone(),
                    node: INPUT_NODE_FOO.clone(),
                    references: vec![sp_libunistring, sp_libidn2],
                    nar_size: 361136,
                    nar_sha256: nixbase32::decode_fixed(
                        "1cv997nzxbd91jhmzwnhxa1ahlzp5ffli8m4a5npcq8zg0vb1kwg",
                    )
                    .unwrap(),
                    signatures: vec![],
                    deriver: None,
                    ca: None,
                },
            ),
        ])
    }

    #[test]
    fn test_export_references_graph_non_structured_attrs() {
        let aterm_bytes = r#"Derive([("out","/nix/store/pp17lwra2jkx8rha15qabg2q3wij72lj-foo","","")],[],[],":",":",[],[("builder",":"),("exportReferencesGraph","blub /nix/store/dbghhbq1x39yxgkv3vkgfwbxrmw9nfzi-hello-2.12.1"),("name","foo"),("out","/nix/store/pp17lwra2jkx8rha15qabg2q3wij72lj-foo"),("system",":")])"#.as_bytes();
        let derivation = UnverifiedDerivation::from_aterm_bytes(aterm_bytes).expect("must parse");
        let inputs = hello_closure_inputs();

        let build_request =
            derivation_into_build_request(derivation, &inputs).expect("must succeed");

        let expected_blub = r#"/nix/store/7n0mbqydcipkpbxm24fab066lxk68aqk-libunistring-1.1

1
/nix/store/7n0mbqydcipkpbxm24fab066lxk68aqk-libunistring-1.1
/nix/store/dbghhbq1x39yxgkv3vkgfwbxrmw9nfzi-hello-2.12.1

2
/nix/store/dbghhbq1x39yxgkv3vkgfwbxrmw9nfzi-hello-2.12.1
/nix/store/ddwyrxif62r8n6xclvskjyy6szdhvj60-glibc-2.39-5
/nix/store/ddwyrxif62r8n6xclvskjyy6szdhvj60-glibc-2.39-5

3
/nix/store/ddwyrxif62r8n6xclvskjyy6szdhvj60-glibc-2.39-5
/nix/store/rxganm4ibf31qngal3j3psp20mak37yy-xgcc-13.2.0-libgcc
/nix/store/s32cldbh9pfzd9z82izi12mdlrw0yf8q-libidn2-2.3.7
/nix/store/rxganm4ibf31qngal3j3psp20mak37yy-xgcc-13.2.0-libgcc

0
/nix/store/s32cldbh9pfzd9z82izi12mdlrw0yf8q-libidn2-2.3.7

2
/nix/store/7n0mbqydcipkpbxm24fab066lxk68aqk-libunistring-1.1
/nix/store/s32cldbh9pfzd9z82izi12mdlrw0yf8q-libidn2-2.3.7
"#;

        assert_eq!(
            vec![AdditionalFile {
                path: "build/blub".into(),
                contents: Bytes::from(expected_blub),
            }],
            build_request.additional_files
        );
    }

    #[test]
    fn test_export_references_graph_structured_attrs() {
        let aterm_bytes = r#"Derive([("out","/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh","","")],[],[],"x86_64-linux",":",[],[("__json","{\"builder\":\":\",\"exportReferencesGraph\":{\"blub\":[\"/nix/store/dbghhbq1x39yxgkv3vkgfwbxrmw9nfzi-hello-2.12.1\"]},\"name\":\"script.sh\",\"system\":\"x86_64-linux\"}"),("out","/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh")])"#.as_bytes();
        let derivation = UnverifiedDerivation::from_aterm_bytes(aterm_bytes).expect("must parse");
        let inputs = hello_closure_inputs();

        let build_request =
            derivation_into_build_request(derivation, &inputs).expect("must succeed");

        let expected_json = r#"{"blub":[{"closureSize":1828984,"narHash":"sha256:11vm2x1ajhzsrzw7lsyss51mmr3b6yll9wdjn51bh7liwkpc8ila","narSize":1828984,"path":"/nix/store/7n0mbqydcipkpbxm24fab066lxk68aqk-libunistring-1.1","references":["/nix/store/7n0mbqydcipkpbxm24fab066lxk68aqk-libunistring-1.1"]},{"closureSize":32696176,"narHash":"sha256:0alzbhjxdcsmr1pk7z0bdh46r2xpq3xs3k9y82bi4bx5pklcvw5x","narSize":226560,"path":"/nix/store/dbghhbq1x39yxgkv3vkgfwbxrmw9nfzi-hello-2.12.1","references":["/nix/store/dbghhbq1x39yxgkv3vkgfwbxrmw9nfzi-hello-2.12.1","/nix/store/ddwyrxif62r8n6xclvskjyy6szdhvj60-glibc-2.39-5"]},{"closureSize":32469616,"narHash":"sha256:1zw5p05fh0k836ybfxkskv8apcv2m3pm2wa6y90wqn5w5kjyj13c","narSize":30119936,"path":"/nix/store/ddwyrxif62r8n6xclvskjyy6szdhvj60-glibc-2.39-5","references":["/nix/store/ddwyrxif62r8n6xclvskjyy6szdhvj60-glibc-2.39-5","/nix/store/rxganm4ibf31qngal3j3psp20mak37yy-xgcc-13.2.0-libgcc","/nix/store/s32cldbh9pfzd9z82izi12mdlrw0yf8q-libidn2-2.3.7"]},{"closureSize":159560,"narHash":"sha256:10q8iyvfmpfck3yiisnj1j8vp6lq3km17r26sr95zpdf9mgmk69s","narSize":159560,"path":"/nix/store/rxganm4ibf31qngal3j3psp20mak37yy-xgcc-13.2.0-libgcc","references":[]},{"closureSize":2190120,"narHash":"sha256:1cv997nzxbd91jhmzwnhxa1ahlzp5ffli8m4a5npcq8zg0vb1kwg","narSize":361136,"path":"/nix/store/s32cldbh9pfzd9z82izi12mdlrw0yf8q-libidn2-2.3.7","references":["/nix/store/7n0mbqydcipkpbxm24fab066lxk68aqk-libunistring-1.1","/nix/store/s32cldbh9pfzd9z82izi12mdlrw0yf8q-libidn2-2.3.7"]}],"builder":":","exportReferencesGraph":{"blub":["/nix/store/dbghhbq1x39yxgkv3vkgfwbxrmw9nfzi-hello-2.12.1"]},"name":"script.sh","outputs":{"out":"/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh"},"system":"x86_64-linux"}"#;
        let expected_sh = "declare builder=':'\ndeclare name='script.sh'\ndeclare -A outputs=(['out']='/nix/store/knq92bscsfi5xzvhf8icj2kbwddkk5m4-script.sh' )\ndeclare system='x86_64-linux'\n";

        assert_eq!(
            vec![
                AdditionalFile {
                    path: "build/.attrs.json".into(),
                    contents: Bytes::from(expected_json),
                },
                AdditionalFile {
                    path: "build/.attrs.sh".into(),
                    contents: Bytes::from(expected_sh),
                },
            ],
            build_request.additional_files
        );
    }

    #[test]
    fn test_required_system_features_constraints() {
        let normal_aterm = br#"Derive([("out","/nix/store/fhaj6gmwns62s6ypkcldbaj2ybvkhx3p-foo","","")],[],[],"x86_64-linux","/bin/sh",["-c",":"],[("builder","/bin/sh"),("name","foo"),("out","/nix/store/fhaj6gmwns62s6ypkcldbaj2ybvkhx3p-foo"),("system","x86_64-linux")])"#;
        let normal_drv = UnverifiedDerivation::from_aterm_bytes(normal_aterm).expect("must parse");
        let normal_req =
            derivation_into_build_request(normal_drv, &BTreeMap::new()).expect("must succeed");
        assert!(
            !normal_req
                .constraints
                .iter()
                .any(|c| matches!(c, BuildConstraints::AvailableReadOnlyPath(_))),
            "normal derivation should not expose host device/sys paths"
        );

        let rocm_aterm = br#"Derive([("out","/nix/store/fhaj6gmwns62s6ypkcldbaj2ybvkhx3p-foo","","")],[],[],"x86_64-linux","/bin/sh",["-c",":"],[("builder","/bin/sh"),("name","foo"),("out","/nix/store/fhaj6gmwns62s6ypkcldbaj2ybvkhx3p-foo"),("requiredSystemFeatures","big-parallel rocm-gpu"),("system","x86_64-linux")])"#;
        let rocm_drv = UnverifiedDerivation::from_aterm_bytes(rocm_aterm).expect("must parse");
        let rocm_req =
            derivation_into_build_request(rocm_drv, &BTreeMap::new()).expect("must succeed");
        assert!(
            rocm_req
                .constraints
                .contains(&BuildConstraints::AvailableReadOnlyPath("/dev/kfd".into()))
        );
        assert!(
            rocm_req
                .constraints
                .contains(&BuildConstraints::AvailableReadOnlyPath("/dev/dri".into()))
        );
        assert!(
            rocm_req
                .constraints
                .contains(&BuildConstraints::AvailableReadOnlyPath("/sys".into()))
        );
        assert!(
            !rocm_req
                .constraints
                .contains(&BuildConstraints::AvailableReadOnlyPath("/dev/kvm".into()))
        );
    }
}
