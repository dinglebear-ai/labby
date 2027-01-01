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
__labby_odd() {
    \builtin local both
    both=$(\builtin declare -p PROMPT_COMMAND PS0 2>/dev/null) || \builtin :
    [[ $'\n'$both =~ $'\n''declare -'[a-zA-Z]*[rx] ]]
}
if [[ $- == *i* && ! -o posix ]] \
    && ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404)) \
    && ! __labby_odd; then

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
        { \builtin local - __labby_status="$?" __labby_code="$?" __labby_lost= __labby_value
            \builtin set +x; } 2>/dev/null
        if [[ ${1-} != last ]] && ! __labby_leads; then
            # Another command ran since, so $? is not the one to tell. The last
            # hook has it.
            if [[ ${PROMPT_COMMAND[*]-} == *"$__labby_last"* ]]; then
                \builtin return "$__labby_status"
            fi
            __labby_code=
        fi
        if [[ ${1-} != last && ${PROMPT_COMMAND[*]-} != *"$__labby_second"* ]]; then
            __labby_lost=$__labby_own
        fi
        if ! \builtin shopt -q promptvars; then
            [[ -z ${PS0-} ]] || PS0=${PS0//"$__labby_before"/}
            __labby_told=0
        elif [[ ${PS0-} != *"$__labby_before"* ]]; then
            PS0=${PS0-}$__labby_before
            __labby_told=0
        fi
        if ((!__labby_told)); then
            __labby_told=1
            __labby_escape "$PWD"
            \builtin printf '\e]633;%s;%s\a' "D;$__labby_code" "$__labby_secret" \
                A "$__labby_secret" "P;Cwd=$__labby_value" "$__labby_secret" >&2
            __labby_entry=$(HISTTIMEFORMAT='' \builtin history 1)
        fi
        __labby_add
        if [[ -n $__labby_lost ]]; then
            # Only the hook was taken over, as with ("$PROMPT_COMMAND" more), so
            # the person's own runs from here this once.
            (\builtin exit "$__labby_status")
            \builtin eval "$__labby_lost"
        fi
        \builtin return "$__labby_status"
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

    # Labby's hook goes before the person's own, on a line of its own, as
    # bash-preexec knows by the lines what is no command. It hands on $?, which
    # with the `&&` is an error for neither `set -e` nor a trap.
    #
    # From bash 5.1 on there can be more than one entry, each with the $? and
    # $PIPESTATUS of the command: the hook, the person's first one, the hook again
    # and the person's others. What sets the first entry anew takes the hook's
    # place. The second then does not run, as it is the one that was to go, and
    # the third puts the hook back.
    __labby_hook=$'{\n__labby_prompt\n} && \\builtin :'
    __labby_last=$'{\n__labby_prompt last\n} && \\builtin :'

    # Whether nothing runs before the hook but what hands on $?.
    __labby_leads() {
        [[ ${PROMPT_COMMAND-} == "$__labby_hook"* \
            || ${PROMPT_COMMAND-} == $'__bp_precmd_invoke_cmd\n'"$__labby_hook"* ]]
    }

    # Put the hooks where they belong, unless $PROMPT_COMMAND is as they left it.
    # Where the hook is in it, the person's own first one would be, had there
    # been no hook. bash-preexec first has to find what it wrote.
    __labby_add() {
        { \builtin local - IFS=' ' __labby_one __labby_value; \builtin set +x; } 2>/dev/null
        \builtin local -a __labby_all
        if ((__labby_entries)); then
            case ${PROMPT_COMMAND[*]-} in
                "${__labby_left:- }" | *__bp_install*) \builtin return 0 ;;
            esac
        elif __labby_leads; then
            \builtin return 0
        fi
        if __labby_odd; then
            \builtin return 0
        fi
        if ((!__labby_entries)); then
            for __labby_one in "${!PROMPT_COMMAND[@]}"; do
                __labby_value=${PROMPT_COMMAND[__labby_one]}
                __labby_value=${__labby_value//"$__labby_hook;"/}
                __labby_value=${__labby_value//$'\n'"$__labby_hook"/}
                __labby_value=${__labby_value//"$__labby_hook"/'\builtin :'}
                # The first one without a number, which would make it a list.
                if ((__labby_one)); then
                    PROMPT_COMMAND[__labby_one]=$__labby_value
                else
                    PROMPT_COMMAND=$__labby_value
                fi
            done
            PROMPT_COMMAND=$__labby_hook${PROMPT_COMMAND:+;$PROMPT_COMMAND}
            \builtin return 0
        fi
        # A hook that a file adds each time it is read is there once.
        __labby_all=()
        for __labby_one in "${PROMPT_COMMAND[@]}"; do
            case $__labby_one in
                "$__labby_last" | "$__labby_second") \builtin continue ;;
                "$__labby_hook") __labby_one=$__labby_own ;;
            esac
            __labby_one=${__labby_one//"$__labby_hook"/"${__labby_own:-\\builtin :}"}
            for __labby_value in "${__labby_all[@]}"; do
                [[ -z $__labby_left || $__labby_one != "$__labby_value" ]] || __labby_one=
            done
            [[ -z $__labby_one ]] || __labby_all+=("$__labby_one")
        done
        __labby_own=${__labby_all[0]-}
        __labby_second=${__labby_own:+$'case ${PROMPT_COMMAND[*]-} in\n*"$__labby_hook"*)\n'$__labby_own$'\n;; esac'}
        PROMPT_COMMAND=("$__labby_hook" "$__labby_second" "$__labby_last" "${__labby_all[@]:1}")
        __labby_left=${PROMPT_COMMAND[*]}
    }
    __labby_told=0
    __labby_entries=0
    __labby_own=
    __labby_second=
    __labby_left=
    if ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 501)) \
        && [[ ${PROMPT_COMMAND[*]-} != *__bp_install* ]]; then
        __labby_entries=1
    fi
    __labby_add

    # A startup file that is read again can take the hooks and $PS0 away, and
    # nothing would tell of the end of that command, nor of any other. So they
    # are put back as soon as it was read.
    if [[ -z $(\builtin trap -p RETURN) ]]; then
        \builtin trap '((${#BASH_SOURCE[@]})) || __labby_add' RETURN
    fi
else
    \unset -f __labby_odd
fi
