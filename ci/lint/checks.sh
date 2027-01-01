#!/usr/bin/env bash
set -euo pipefail

python3 ci/lint/pins.py
python3 -B -m unittest discover -s ci/lint -p test_production.py
python3 ci/lint/trace_io.py

actionlint -shellcheck= -pyflakes=

deslop-please --lang rust --allow ci/lint/cycles.allow \
  --ignore tangle,field-leak,shallow-module,wide-directory,long-file,time-in-test

git ls-files -z -- '*.md' | xargs -0 npx --yes markdownlint-cli@0.50.1 --config ci/lint/markdown.json
git ls-files -z -- '*.md' | xargs -0 lychee --offline --include-fragments --no-progress

git ls-files -z -- '*.sh' 'packaging/macos/scripts/*install' |
  while IFS= read -r -d '' file; do
    case "$(head -n 1 "$file")" in
      *"/sh"|*" sh") sh -n "$file" ;;
      *) bash -n "$file" ;;
    esac
    shellcheck --include=2148,2164,3010,3040 "$file"
  done

git ls-files -z -- '*.py' | xargs -0 ruff check --isolated --target-version py312 \
  --select ASYNC210,ASYNC220,ASYNC221,ASYNC222,ASYNC230,ASYNC251,B006,DTZ001,DTZ003,DTZ006,PGH004,S112,S113

git ls-files -z -- '*.ts' '*.mjs' '*.js' | xargs -0 node_modules/.bin/eslint --config ci/lint/eslint.config.mjs
git ls-files -z -- '*.ts' '*.mjs' '*.js' | xargs -0 node_modules/.bin/oxlint --import-plugin -A all -D import/no-cycle

cd agent-support/opencode
npm run type-check
npx --yes publint@0.3.25 --pack npm --level error
