# Nook's program status integration for fish (OSC 7501), sourced through
# --init-command after the user's configuration.
function __nook_status_preexec --on-event fish_preexec
    @report@ working fish $argv[1]
end

function __nook_status_postexec --on-event fish_postexec
    set -l exit_status $status
    switch $exit_status
        case 0
            @report@ done fish
        case 130
            @report@ idle fish
        case '*'
            @report@ error fish "exit status $exit_status"
    end
end

function __nook_status_exit --on-event fish_exit
    @report@ clear fish
end
