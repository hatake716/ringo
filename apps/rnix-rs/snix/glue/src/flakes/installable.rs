//! Nix flake installable parser (`flakeRef#attrPath^outputs`).

/// Target command context controlling default attribute path lookup order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallableKind {
    Build,
    Eval,
    App,
    DevShell,
    NixosConfig,
}

/// Parsed flake installable (e.g., `.#packages.x86_64-linux.hello^out,dev` or `nixpkgs#ripgrep`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlakeInstallable {
    pub flake_ref: String,
    pub attr_path: Vec<String>,
    pub outputs: Option<Vec<String>>,
}

impl FlakeInstallable {
    /// Parse an installable string of the form `<flake_ref>[#<attr_path>][^<outputs>]`.
    pub fn parse(input: &str) -> Self {
        let (before_caret, outputs) = match input.rsplit_once('^') {
            Some((lhs, rhs)) if !rhs.is_empty() => {
                let outs = if rhs == "*" {
                    vec!["*".to_string()]
                } else {
                    rhs.split(',').map(|s| s.to_string()).collect()
                };
                (lhs, Some(outs))
            }
            _ => (input, None),
        };

        let (flake_ref, attr_str) = match before_caret.split_once('#') {
            Some((f, a)) => (f.to_string(), a),
            None => (before_caret.to_string(), ""),
        };

        let attr_path = parse_attr_path(attr_str);

        Self {
            flake_ref: if flake_ref.is_empty() {
                ".".to_string()
            } else {
                flake_ref
            },
            attr_path,
            outputs,
        }
    }

    /// Generate candidate full attribute paths to probe on the evaluated flake outputs,
    /// matching C++ Nix's exact lookup order.
    pub fn candidate_attr_paths(&self, kind: InstallableKind, system: &str) -> Vec<Vec<String>> {
        let mut candidates = Vec::new();
        match kind {
            InstallableKind::Eval => {
                candidates.push(self.attr_path.clone());
            }
            InstallableKind::Build => {
                if self.attr_path.is_empty() {
                    candidates.push(vec![
                        "packages".into(),
                        system.into(),
                        "default".into(),
                    ]);
                    candidates.push(vec!["defaultPackage".into(), system.into()]);
                } else {
                    let mut p1 = vec!["packages".into(), system.into()];
                    p1.extend(self.attr_path.clone());
                    candidates.push(p1);

                    let mut p2 = vec!["legacyPackages".into(), system.into()];
                    p2.extend(self.attr_path.clone());
                    candidates.push(p2);

                    candidates.push(self.attr_path.clone());
                }
            }
            InstallableKind::DevShell => {
                if self.attr_path.is_empty() {
                    candidates.push(vec![
                        "devShells".into(),
                        system.into(),
                        "default".into(),
                    ]);
                    candidates.push(vec!["devShell".into(), system.into()]);
                    candidates.push(vec![
                        "packages".into(),
                        system.into(),
                        "default".into(),
                    ]);
                } else {
                    let mut p1 = vec!["devShells".into(), system.into()];
                    p1.extend(self.attr_path.clone());
                    candidates.push(p1);

                    let mut p2 = vec!["packages".into(), system.into()];
                    p2.extend(self.attr_path.clone());
                    candidates.push(p2);

                    let mut p3 = vec!["legacyPackages".into(), system.into()];
                    p3.extend(self.attr_path.clone());
                    candidates.push(p3);

                    candidates.push(self.attr_path.clone());
                }
            }
            InstallableKind::App => {
                if self.attr_path.is_empty() {
                    candidates.push(vec!["apps".into(), system.into(), "default".into()]);
                    candidates.push(vec!["defaultApp".into(), system.into()]);
                    candidates.push(vec![
                        "packages".into(),
                        system.into(),
                        "default".into(),
                    ]);
                } else {
                    let mut p1 = vec!["apps".into(), system.into()];
                    p1.extend(self.attr_path.clone());
                    candidates.push(p1);

                    let mut p2 = vec!["packages".into(), system.into()];
                    p2.extend(self.attr_path.clone());
                    candidates.push(p2);

                    let mut p3 = vec!["legacyPackages".into(), system.into()];
                    p3.extend(self.attr_path.clone());
                    candidates.push(p3);

                    candidates.push(self.attr_path.clone());
                }
            }
            InstallableKind::NixosConfig => {
                if let Some(host) = self.attr_path.first() {
                    if host == "nixosConfigurations" {
                        candidates.push(self.attr_path.clone());
                    } else {
                        let mut p = vec!["nixosConfigurations".into()];
                        p.extend(self.attr_path.clone());
                        candidates.push(p);
                    }
                }
            }
        }
        candidates
    }
}

/// Parse a Nix attribute path supporting quoted segments like `a."b.c".d`.
pub fn parse_attr_path(input: &str) -> Vec<String> {
    if input.is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut chars = input.chars().peekable();
    let mut in_quotes = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '\\' {
                if let Some(esc) = chars.next() {
                    cur.push(esc);
                }
            } else if ch == '"' {
                in_quotes = false;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == '.' {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_installable() {
        let inst = FlakeInstallable::parse("github:NixOS/nixpkgs#\"python3.12\".pkgs.pytest^out");
        assert_eq!(inst.flake_ref, "github:NixOS/nixpkgs");
        assert_eq!(inst.attr_path, vec!["python3.12", "pkgs", "pytest"]);
        assert_eq!(inst.outputs, Some(vec!["out".to_string()]));

        let cands = inst.candidate_attr_paths(InstallableKind::Build, "x86_64-linux");
        assert_eq!(
            cands[0],
            vec!["packages", "x86_64-linux", "python3.12", "pkgs", "pytest"]
        );
    }
}
