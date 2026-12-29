# Labby's shell integration for zsh. See `host/terminal/integration.rs`.
#
# This is .zshenv in a $ZDOTDIR of Labby's. Without that variable, zsh goes on
# with the person's own files. So this reads only the one it stands in for.
'builtin' 'unset' 'ZDOTDIR'
'builtin' 'typeset' '-g' '+x' _labby_secret="${LABBY_SHELL_SECRET-}"
'builtin' 'unset' 'LABBY_SHELL_SECRET'

{
    if [[ -r "${HOME}/.zshenv" ]]; then
        # Ended so under `err_exit`, it would end the shell too.
        'builtin' 'source' '--' "${HOME}/.zshenv" || 'builtin' ':'
    fi
} always {
    # A trace of any of this must not show the secret.
    if [[ -o 'interactive' && -n "${_labby_secret:+1}" ]]; then
        # Make a value fit for a mark, in $_labby_value.
        function _labby_escape {
            'builtin' 'emulate' '-L' 'zsh'
            'builtin' 'local' from to
            _labby_value="${1[1,3000]}"
            for from in '\' ';' $'\n' $'\r' $'\t' $'\a' $'\e'; do
                'builtin' 'printf' '-v' to '\\x%02x' "'${from}"
                _labby_value="${_labby_value//${from}/${to}}"
            done
            _labby_value="${_labby_value//[$'\x01'-$'\x1f'$'\x7f']/}"
        }

        # Before a prompt: how the last command ended, and where the shell is.
        function _labby_precmd {
            {
                'builtin' 'local' code="${1:-$?}"
                'builtin' 'emulate' '-L' 'zsh' '-o' 'no_xtrace'
            } 2>/dev/null
            'builtin' 'local' _labby_value
            _labby_escape "${PWD}"
            'builtin' 'printf' '\e]633;%s;%s\a' "D;${code}" "${_labby_secret}" \
                A "${_labby_secret}" "P;Cwd=${_labby_value}" "${_labby_secret}" >&2
        }

        # Before a command runs, with its line.
        function _labby_preexec {
            { 'builtin' 'emulate' '-L' 'zsh' '-o' 'no_xtrace'; } 2>/dev/null
            'builtin' 'local' _labby_value
            _labby_escape "${1-}"
            'builtin' 'printf' '\e]633;%s;%s\a' "E;${_labby_value}" "${_labby_secret}" \
                C "${_labby_secret}" >&2
        }

        # At the first prompt all startup files have been read. The hooks go
        # around the person's own, so that what those print is no command's.
        function _labby_first {
            {
                'builtin' 'local' code=$? percent
                [[ -o 'prompt_percent' ]] && percent=1
                'builtin' 'emulate' '-L' 'zsh' '-o' 'no_xtrace'
            } 2>/dev/null
            'builtin' 'typeset' '-ga' precmd_functions preexec_functions
            precmd_functions=(_labby_precmd "${(@)precmd_functions:#_labby_first}")
            preexec_functions=("${(@)preexec_functions}" _labby_preexec)
            # Zsh shows this after a command's output and before the hooks, so
            # here the end of the output is marked exactly. An end that comes
            # again with the hook says nothing new.
            [[ -z "${percent}" || "${(t)PROMPT_EOL_MARK}" == *(readonly|export)* ]] ||
                'builtin' 'typeset' '-g' PROMPT_EOL_MARK="%{"$'\e]633;D;%?;'"${_labby_secret}"$'\a'"%}${PROMPT_EOL_MARK-%B%S%#%s%b}"
            'builtin' 'unfunction' _labby_first
            _labby_precmd "${code}"
        }
        function _labby_defer {
            'builtin' 'emulate' '-L' 'zsh'
            'builtin' 'typeset' '-ga' precmd_functions
            precmd_functions=(_labby_first "${(@)precmd_functions}")
        }
        _labby_defer
        'builtin' 'unfunction' _labby_defer
    fi
}
