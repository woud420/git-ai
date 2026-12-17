" Reports each save to git-ai as a known-human edit, so that an agent's next
" checkpoint does not claim the lines typed here. See ../README.md.
if exists('g:loaded_git_ai') || !(has('nvim') || (has('job') && has('timers')))
  finish
endif
let g:loaded_git_ai = 1

augroup git_ai
  autocmd!
  autocmd BufWritePost * call git_ai#saved(expand('<afile>:p'))
  autocmd VimLeavePre * call git_ai#report()
augroup END
