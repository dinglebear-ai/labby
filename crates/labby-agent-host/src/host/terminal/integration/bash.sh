# Labby's shell integration for bash. See `host/terminal/integration.rs`.
#
# This is $ENV of a login shell started with --posix, which reads it in place of
# all other startup files. First make it the shell it would have been.
\unset ENV
\set +o posix
\shopt -u inherit_errexit 2>/dev/null
MAILCHECK=60
\export -n HISTFILE
__labby_secret=$LABBY_SHELL_SECRET
\unset LABBY_SHELL_SECRET
\export -n __labby_secret

if [ -r /etc/profile ]; then
    . /etc/profile
fi
if [ -r ~/.bash_profile ]; then
    . ~/.bash_profile
elif [ -r ~/.bash_login ]; then
    . ~/.bash_login
elif [ -r ~/.profile ]; then
    . ~/.profile
fi

# Then add the hooks. $PS0, which is shown before a command runs, came with bash
# 4.4. What is exported would reach other shells, which lack the functions, and
# what is read-only is not to be changed.
__labby_odd=$(\builtin declare -p PROMPT_COMMAND PS0 2>/dev/null)
if [[ $- == *i* && ! -o posix ]] \
    && ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404)) \
    && [[ ! $'\n'$__labby_odd =~ $'\n''declare -'[a-zA-Z]*[rx] ]]; then

    # Make a value fit for a mark, in $__labby_value.
    __labby_escape() {
        \builtin local LC_ALL=C from to
        __labby_value=${1:0:3000}
        for from in '\' ';' $'\n' $'\r' $'\t' $'\a' $'\e'; do
            \builtin printf -v to '\\x%02x' "'$from"
            __labby_value=${__labby_value//"$from"/"$to"}
        done
        __labby_value=${__labby_value//[$'\001'-$'\037'$'\177']/}
    }

    # Before a prompt: how the last command ended, and where the shell is.
    __labby_prompt() {
        \builtin local status=$? __labby_value
        __labby_escape "$PWD"
        \builtin printf '\e]633;%s;%s\a' "D;$status" "$__labby_secret" \
            A "$__labby_secret" "P;Cwd=$__labby_value" "$__labby_secret" >&2
        __labby_entry=$(HISTTIMEFORMAT='' \builtin history 1)
        if \builtin shopt -q promptvars; then
            if [[ ${PS0-} != *'$(__labby_command)'* ]]; then
                PS0=${PS0-}'$(__labby_command)'
            fi
        else
            PS0=${PS0//'$(__labby_command)'/}
        fi
        # Older ones hand what a hook returns on to the next, as $?.
        if [[ -z ${__labby_passes-} || $- == *e* ]]; then
            \builtin return 0
        fi
        \builtin return "$status"
    }

    # Before a command runs, in a subshell: its line, from the history. One that
    # the history did not take is not known, as it can be one that a person
    # keeps out of it.
    __labby_command() {
        \builtin local entry __labby_value= line=
        entry=$(HISTTIMEFORMAT='' \builtin history 1)
        if [[ ! -o history ]]; then
            entry=
        elif [[ $entry == "$__labby_entry" ]]; then
            # Unless only the same line again is left out.
            case :${HISTCONTROL-}:${HISTIGNORE-} in
                *:ignorespace:* | *:ignoreboth:*) entry= ;;
                *:) ;;
                *) entry= ;;
            esac
        fi
        if [[ $entry =~ ^\ *[0-9]+[\ *]\ (.*)$ ]]; then
            line=${BASH_REMATCH[1]}
        fi
        __labby_escape "$line"
        \builtin printf '\e]633;%s;%s\a' "E;$__labby_value" "$__labby_secret" \
            C "$__labby_secret"
    }

    if ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 501)); then
        PROMPT_COMMAND=(__labby_prompt ${PROMPT_COMMAND[@]+"${PROMPT_COMMAND[@]}"})
    else
        __labby_passes=1
        PROMPT_COMMAND=__labby_prompt${PROMPT_COMMAND:+$'\n'$PROMPT_COMMAND}
    fi
fi
\unset __labby_odd
