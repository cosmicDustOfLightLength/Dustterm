if [[ -r "$ZDOTDIR/.zshrc" ]]; then
    source "$ZDOTDIR/.zshrc"
fi
__dustterm_user_zdotdir=${ZDOTDIR:-$HOME}

ZDOTDIR=$__dustterm_user_zdotdir
