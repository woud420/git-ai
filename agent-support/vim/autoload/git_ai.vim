" The saves made by one command, such as :wall, go out in one report as soon as
" that command ends, or when Vim exits first, as it does after :wq.

let s:version = '1.0.0'
let s:pending = []

function! git_ai#saved(path) abort
  if !get(g:, 'git_ai_enabled', 1) || index(s:pending, a:path) >= 0
        \ || !s:in_repository(a:path)
    return
  endif
  if empty(s:pending)
    call timer_start(0, {_ -> git_ai#report()})
  endif
  call add(s:pending, a:path)
endfunction

function! git_ai#report() abort
  let paths = s:pending
  let s:pending = []
  let command = s:command()
  if empty(paths) || empty(command)
    return
  endif
  try
    " git-ai reads the saved files itself, so the report carries paths only.
    let argv = [command, 'checkpoint', 'known_human', '--hook-input', json_encode({
          \ 'editor': has('nvim') ? 'neovim' : 'vim',
          \ 'editor_version': s:editor_version(),
          \ 'extension_version': s:version,
          \ 'cwd': getcwd(),
          \ 'edited_filepaths': paths,
          \ })]
    if has('nvim')
      call luaeval('require("git_ai").spawn(_A)', argv)
    else
      call job_start(argv, {'in_io': 'null', 'out_io': 'null', 'err_io': 'null',
            \ 'stoponexit': ''})
    endif
  catch
    " A failed report must never get in the way of saving.
  endtry
endfunction

" Files inside a Git directory, such as COMMIT_EDITMSG, are not code, and a
" path outside every repository would make git-ai reject the whole report.
function! s:in_repository(path) abort
  if a:path =~# '[\/]\.git[\/]'
    return 0
  endif
  let dir = fnamemodify(a:path, ':h')
  while getftype(dir . '/.git') ==# ''
    let parent = fnamemodify(dir, ':h')
    if parent ==# dir
      return 0
    endif
    let dir = parent
  endwhile
  return 1
endfunction

function! s:command() abort
  let command = get(g:, 'git_ai_command', '')
  if empty(command)
    let command = exepath('git-ai')
  endif
  if empty(command)
    let command = expand('~/.git-ai/bin/git-ai')
  endif
  return executable(command) ? command : ''
endfunction

function! s:editor_version() abort
  if has('nvim')
    return luaeval('tostring(vim.version())')
  endif
  return printf('%d.%d.%d', v:version / 100, v:version % 100,
        \ exists('v:versionlong') ? v:versionlong % 10000 : 0)
endfunction
