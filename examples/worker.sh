#!/bin/sh
# Build a disposable repository. Never touches the caller's checkout.
set -eu
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR
dir=$(mktemp -d)
echo "Example repository: $dir"
cd "$dir"
git init -q -b main
git config user.name "Verdict fixture"
git config user.email fixture@example.org
git config core.hooksPath /dev/null
git config commit.gpgsign false
cat >jobs.py <<'PY'
def take(pending):
    return pending.pop(0) if pending else None
PY
cat >worker.py <<'PY'
from jobs import take

def tick(pending):
    return take(pending).run()
PY
git add .
git commit -qm "Process pending jobs"
cat >jobs.py <<'PY'
def take(pending):
    return pending.pop(0)
PY
cat >worker.py <<'PY'
from jobs import take

def tick(pending):
    try:
        job = take(pending)
    except IndexError:
        return "idle"
    return job.run()
PY
git add .
git commit -qm "Fix idle workers crashing on empty queues"
git switch -qc return-none
cat >jobs.py <<'PY'
def take(pending):
    return pending.pop(0) if pending else None
PY
git commit -qam "Return None for an empty queue"
printf 'cd "%s"\n' "$dir"
echo 'verdict check --base main'
