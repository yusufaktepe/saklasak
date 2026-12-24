# fish completion for saklasak.
# Install: saklasak completions fish > ~/.config/fish/completions/saklasak.fish

# Entry IDs with previews as descriptions, newest first.
function __saklasak_entries
    saklasak history --preview-length 60 $argv 2>/dev/null | string replace -r '^(\d+): +' '$1\t'
end

function __saklasak_histories
    saklasak list-histories --raw 2>/dev/null
end

# All but the active history, which backup-item refuses as its destination.
function __saklasak_other_histories
    set -l active (saklasak get-history 2>/dev/null)
    for name in (__saklasak_histories)
        test "$name" = "$active"; or printf '%s\n' $name
    end
end

# The command: always the first word after saklasak. A later argument that
# happens to be a command name (a history called merge) is not one.
function __saklasak_cmd
    set -l tokens (commandline -opc)
    set -q tokens[2]; and printf '%s\n' $tokens[2]
end

# True when the command is one of $argv.
function __saklasak_is
    set -l cmd (__saklasak_cmd)
    test -n "$cmd"; and contains -- $cmd $argv
end

# True before the command is typed.
function __saklasak_no_cmd
    set -l tokens (commandline -opc)
    not set -q tokens[2]
end

# Number of positional arguments typed after the command.
function __saklasak_nargs
    set -l tokens (commandline -opc)
    set -e tokens[1..2]
    count (string match -v -- '-*' $tokens)
end

# True when the command is $argv[1] and fewer than $argv[2] arguments follow.
function __saklasak_at
    __saklasak_is $argv[1]; or return 1
    test (__saklasak_nargs) -lt $argv[2]
end

complete -c saklasak -f
complete -c saklasak -n __saklasak_no_cmd -s h -l help -d 'Show help'
complete -c saklasak -n __saklasak_no_cmd -l version -d 'Print the version'

set -l top __saklasak_no_cmd
complete -c saklasak -n $top -a history -d 'List IDs and previews'
complete -c saklasak -n $top -a search -d 'Find a substring in stored text'
complete -c saklasak -n $top -a select -d 'Put an entry on the clipboard'
complete -c saklasak -n $top -a get -d 'Write the original bytes to stdout'
complete -c saklasak -n $top -a get-type -d 'Print the MIME type of an entry'
complete -c saklasak -n $top -a get-path -d 'Print the file path of an image entry'
complete -c saklasak -n $top -a history-size -d 'Count entries in the active history'
complete -c saklasak -n $top -a add -d 'Store text'
complete -c saklasak -n $top -a add-image -d 'Store an image'
complete -c saklasak -n $top -a replace -d 'Replace an entry with text'
complete -c saklasak -n $top -a replace-image -d 'Replace an entry with an image'
complete -c saklasak -n $top -a merge -d 'Join text entries and select the result'
complete -c saklasak -n $top -a fav -d 'Mark favourites'
complete -c saklasak -n $top -a unfav -d 'Unmark favourites'
complete -c saklasak -n $top -a delete -d 'Delete entries'
complete -c saklasak -n $top -a list-histories -d 'List histories'
complete -c saklasak -n $top -a get-history -d 'Print the active history name'
complete -c saklasak -n $top -a switch-history -d 'Switch to a history'
complete -c saklasak -n $top -a rename-history -d 'Rename a history'
complete -c saklasak -n $top -a backup-item -d 'Copy an entry to another history'
complete -c saklasak -n $top -a backup-history -d 'Copy a history to a new one'
complete -c saklasak -n $top -a empty -d 'Clear the active history'
complete -c saklasak -n $top -a delete-history -d 'Delete a history'
complete -c saklasak -n $top -a daemon -d 'Run the clipboard watcher'
complete -c saklasak -n $top -a pause -d 'Pause capture'
complete -c saklasak -n $top -a resume -d 'Resume capture'
complete -c saklasak -n $top -a status -d 'Show capture state and daemon'
complete -c saklasak -n $top -a quit -d 'Stop the daemon'
complete -c saklasak -n $top -a settings -d 'List all settings'
complete -c saklasak -n $top -a history-limit -d 'Entries kept per history'
complete -c saklasak -n $top -a preview-length -d 'Preview length in characters'
complete -c saklasak -n $top -a images-support -d 'Image capture on or off'
complete -c saklasak -n $top -a ignore-trailing -d 'Trailing whitespace handling'
complete -c saklasak -n $top -a max-entry-size -d 'Largest entry stored'
complete -c saklasak -n $top -a set-primary -d 'Also set the primary selection'
complete -c saklasak -n $top -a compact -d 'Remove unused image files and rebuild the database'
complete -c saklasak -n $top -a completions -d 'Print a completion script'

# Listing flags.
for cmd in history search
    complete -c saklasak -n "__saklasak_is $cmd" -l favourites -d 'Only favourites'
    complete -c saklasak -n "__saklasak_is $cmd" -l use-index -d 'Label rows with positions'
    complete -c saklasak -n "__saklasak_is $cmd" -l reverse -d 'Oldest first'
    complete -c saklasak -n "__saklasak_is $cmd" -l raw -d 'Only previews'
    complete -c saklasak -n "__saklasak_is $cmd" -l zero -d 'NUL-terminated rows'
    complete -c saklasak -n "__saklasak_is $cmd" -l full -d 'Keep line breaks'
    complete -c saklasak -n "__saklasak_is $cmd" -l preview-length -x -a 'off 40 80 160 320' -d 'Preview length'
end
complete -c saklasak -n '__saklasak_is history' -l images -d 'Only images'
complete -c saklasak -n '__saklasak_is search' -s i -d 'Ignore case'

# Entry arguments.
complete -c saklasak -k -n '__saklasak_at select 1; or __saklasak_at get 1; or __saklasak_at get-type 1' -a '(__saklasak_entries)'
complete -c saklasak -k -n '__saklasak_at get-path 1' -a '(__saklasak_entries --images)'
complete -c saklasak -k -n '__saklasak_at replace 1; or __saklasak_at replace-image 1; or __saklasak_at backup-item 1' -a '(__saklasak_entries)'
complete -c saklasak -k -n '__saklasak_is merge fav delete' -a '(__saklasak_entries)'
complete -c saklasak -k -n '__saklasak_is unfav' -a '(__saklasak_entries --favourites)'
complete -c saklasak -n '__saklasak_is merge' -l sep -x -d 'Separator'
complete -c saklasak -n '__saklasak_at add-image 1' -F
complete -c saklasak -n '__saklasak_is replace-image; and not __saklasak_at replace-image 1' -F

# History arguments.
complete -c saklasak -n '__saklasak_at switch-history 1; or __saklasak_at rename-history 1' -a '(__saklasak_histories)'
complete -c saklasak -n '__saklasak_at backup-history 1; or __saklasak_at delete-history 1' -a '(__saklasak_histories)'
complete -c saklasak -n '__saklasak_is backup-item; and not __saklasak_at backup-item 1' -a '(__saklasak_other_histories)'
complete -c saklasak -n '__saklasak_is list-histories' -l raw -d 'Names only'
complete -c saklasak -n '__saklasak_is list-histories' -l counts -d 'With --raw: COUNT<TAB>NAME'
complete -c saklasak -n '__saklasak_is backup-history' -l skip-images -d 'Do not copy images'
complete -c saklasak -n '__saklasak_is empty delete-history' -l force -d 'Include favourites'
complete -c saklasak -n '__saklasak_is daemon' -s v -l verbose -d 'Log captures'

# Setting values.
complete -c saklasak -n '__saklasak_at images-support 1; or __saklasak_at ignore-trailing 1; or __saklasak_at set-primary 1' -a 'on off'
complete -c saklasak -n '__saklasak_at preview-length 1' -a 'off 80 160 320'
complete -c saklasak -n '__saklasak_at history-limit 1' -a '100 250 500 1000'
complete -c saklasak -n '__saklasak_at max-entry-size 1' -a 'off 1M 10M 64M 256M'
complete -c saklasak -n '__saklasak_at completions 1' -a 'zsh fish'
