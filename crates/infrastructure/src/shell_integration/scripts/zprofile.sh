if [[ -r "$ZDOTDIR/.zprofile" ]]; then
    source "$ZDOTDIR/.zprofile"
fi
__dustterm_user_zdotdir=${ZDOTDIR:-$HOME}
ZDOTDIR=$__dustterm_hook_zdotdir
