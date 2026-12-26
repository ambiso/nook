# Ctrl+C and the exit request for a fish opened by `nk --stay`, sourced after
# the user's configuration.
set -g __nook_stay_file $XDG_RUNTIME_DIR/nook-stay-$INVOCATION_ID

# The bindings exist from the first prompt on.
function __nook_stay_prompt --on-event fish_prompt
    if not set -q __nook_stay_ready
        set -g __nook_stay_ready
        for mode in default insert
            for binding in (bind -M $mode ctrl-c 2>/dev/null)
                __nook_stay_bind $binding $mode $mode '__nook_stay_interrupt '
            end
        end
    end
    set -e __nook_stay_line
    set -e __nook_stay_request
end

# Repeat a line that `bind` printed for a mode, with another command first.
function __nook_stay_bind --argument-names binding mode next first
    # `bind` also prints comments.
    string match -q 'bind *' -- $binding
    or return
    set -l preset (string match -r -- '^bind --preset' $binding; or echo bind)
    # A binding that changes the mode itself keeps doing so.
    set -l own (string match -rg -- '^bind(?: --preset)?(?: -M \S+)? -m (\S+)' $binding)
    and set next $own
    set -l rest (string replace -r -- '^bind(?: --preset)?(?: -M \S+)?(?: -m \S+)? ' '' $binding)
    set -l key (string split -m 1 -f 1 -- ' ' $rest)
    set -l commands (string split -m 1 -f 2 -- ' ' $rest)
    eval "$preset -M $mode -m $next $key $first$commands"
end

function __nook_stay_interrupt --argument-names again
    if test "$(commandline; printf .)" != \n.
        return
    end
    if test -n "$again"
        set -g __nook_stay_request quit
        commandline -f exit
        return
    end
    printf '^C\n%s\n' '@hint@'
    # In this mode every key does what it did and returns to the mode it was
    # pressed in, so only an immediate second Ctrl+C finds it active.
    set -l mode $fish_bind_mode
    bind --erase --all --preset -M nook_stay 2>/dev/null
    bind --erase --all --user -M nook_stay 2>/dev/null
    bind --preset -M nook_stay -m $mode '' true
    for binding in (bind -M $mode | string replace __nook_stay_interrupt "'__nook_stay_interrupt again'")
        __nook_stay_bind $binding nook_stay $mode ''
    end
    set fish_bind_mode nook_stay
    commandline -f repaint
end

function __nook_stay_preexec --on-event fish_preexec
    set -g __nook_stay_line $argv[1]
end

function __nook_stay_exit --on-event fish_exit
    set -l request return
    if set -q __nook_stay_request
        set request $__nook_stay_request
    else if set -q __nook_stay_line
        # Only a line that ends in `exit` was meant to leave the shell.
        set -l last (string match -rg '(?:^|[;&|\n])[ \t]*exit(?:[ \t]+([^;&|\n]*))?$' -- "$__nook_stay_line")
        or return
        test -n "$last"; and set request exit
    end
    printf %s $request >$__nook_stay_file
end
