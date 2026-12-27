if [[ -r "$ZDOTDIR/.zshenv" ]]; then
    source "$ZDOTDIR/.zshenv"
fi
__dustterm_user_zdotdir=${ZDOTDIR:-$HOME}
ZDOTDIR=$__dustterm_hook_zdotdir
