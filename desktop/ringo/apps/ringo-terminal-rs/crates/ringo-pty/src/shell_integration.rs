//! Embedded shell integration snippets (OSC 7 CWD + OSC 133 prompt marks).

pub const FISH_INTEGRATION: &str = r#"# ringo-terminal shell integration for fish
if status is-interactive
    function __ringo_osc7 --on-variable PWD
        printf '\033]7;file://%s%s\007' (hostname) (string escape --style=url -- "$PWD")
    end

    function __ringo_prompt_start --on-event fish_prompt
        set -l last_status $status
        printf '\033]133;D;%d\007\033]133;A\007' $last_status
    end

    function __ringo_preexec --on-event fish_preexec
        printf '\033]133;C\007'
    end

    __ringo_osc7
end
"#;

pub const BASH_INTEGRATION: &str = r#"# ringo-terminal shell integration for bash
if [[ $- == *i* ]]; then
    __ringo_osc7() {
        printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "${PWD}"
    }
    __ringo_prompt_cmd() {
        local st=$?
        printf '\033]133;D;%d\007' "$st"
        __ringo_osc7
        printf '\033]133;A\007'
    }
    PROMPT_COMMAND="__ringo_prompt_cmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
fi
"#;

pub const ZSH_INTEGRATION: &str = r#"# ringo-terminal shell integration for zsh
if [[ -o interactive ]]; then
    __ringo_precmd() {
        local st=$?
        printf '\033]133;D;%d\007\033]7;file://%s%s\007\033]133;A\007' "$st" "${HOST:-localhost}" "${PWD}"
    }
    __ringo_preexec() {
        printf '\033]133;C\007'
    }
    autoload -Uz add-zsh-hook
    add-zsh-hook precmd __ringo_precmd
    add-zsh-hook preexec __ringo_preexec
fi
"#;
