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

# With a file that ended so and left `set -e` on, the shell would go too.
if [ -r /etc/profile ]; then
    . /etc/profile || \builtin :
fi
if [ -r ~/.bash_profile ]; then
    . ~/.bash_profile || \builtin :
elif [ -r ~/.bash_login ]; then
    . ~/.bash_login || \builtin :
elif [ -r ~/.profile ]; then
    . ~/.profile || \builtin :
fi

# Then add the hooks. $PS0, which is shown before a command runs, came with bash
# 4.4. What is exported would reach other shells, which lack the functions, and
# what is read-only is not to be changed.
__labby_odd=$(\builtin declare -p PROMPT_COMMAND PS0 2>/dev/null) || \builtin :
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

    # For $PS0. The second part shows nothing, and clears $__labby_told in the
    # shell itself, which a function in the first one cannot.
    __labby_before='$(__labby_command)${__labby_none:__labby_told=0}'
    __labby_none=

    # Before a prompt: how the last command ended, and where the shell is. Not
    # again when no command ran since. What a trace showed of this would tell the
    # secret.
    __labby_prompt() {
        { \builtin local - status="$?" __labby_value; \builtin set +x; } 2>/dev/null
        if ! \builtin shopt -q promptvars; then
            [[ -z ${PS0-} ]] || PS0=${PS0//"$__labby_before"/}
            __labby_told=0
        elif [[ ${PS0-} != *"$__labby_before"* ]]; then
            PS0=${PS0-}$__labby_before
            __labby_told=0
        fi
        if ((__labby_told)); then
            \builtin return "$status"
        fi
        __labby_told=1
        __labby_escape "$PWD"
        \builtin printf '\e]633;%s;%s\a' "D;$status" "$__labby_secret" \
            A "$__labby_secret" "P;Cwd=$__labby_value" "$__labby_secret" >&2
        __labby_entry=$(HISTTIMEFORMAT='' \builtin history 1)
        if [[ ${1-} == last && ${PROMPT_COMMAND-} != *__labby_prompt* ]]; then
            __labby_add
        fi
        \builtin return "$status"
    }

    # Before a command runs, in a subshell: its line, from the history. One that
    # the history did not take is not known, as it can be one that a person
    # keeps out of it.
    __labby_command() {
        { \builtin local - entry __labby_value= line=; \builtin set +x; } 2>/dev/null
        if ((!__labby_told)); then
            # The hook before the prompt is gone, so none would tell of the end.
            # The last command is over, and this is a plain shell now.
            \builtin printf '\e]633;A;%s\a' "$__labby_secret"
            \builtin return
        fi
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

    # Put the hook before the person's own, on a line of its own, as bash-preexec
    # knows by the lines what is no command. It hands on $?, which with the `&&`
    # is an error for neither `set -e` nor a trap.
    #
    # From bash 5.1 on there can be more than one entry, each with the $? and
    # $PIPESTATUS of the command. A startup file that is read again sets the
    # first one only. So the hook is there again as the last one, which puts it
    # back, and the person's own first one is the second now, and runs only
    # behind the hook, not beside the one that took its place. bash-preexec looks
    # for what it wrote in the first one, so there it stays, and nothing is added
    # behind it, which its trap would take for a command.
    __labby_add() {
        \builtin local own="${PROMPT_COMMAND-}" hook=$'{\n__labby_prompt\n} && \\builtin :'
        if ((!__labby_entries)); then
            PROMPT_COMMAND=$hook${own:+$'\n'$own}
            \builtin return
        fi
        if [[ -n $own ]]; then
            own='case ${PROMPT_COMMAND-} in'$'\n*__labby_prompt*)\n'$own$'\n;; esac'
        fi
        PROMPT_COMMAND[1]=$own
        PROMPT_COMMAND[0]=$hook
    }
    __labby_told=0
    __labby_entries=0
    if ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 501)) \
        && [[ ${PROMPT_COMMAND-} != *__bp_install* ]]; then
        __labby_entries=1
        PROMPT_COMMAND[0]=${PROMPT_COMMAND-}
        PROMPT_COMMAND=("$PROMPT_COMMAND" '' "${PROMPT_COMMAND[@]:1}"
            $'{\n__labby_prompt last\n} && \\builtin :')
    fi
    __labby_add
fi
\unset __labby_odd
