"""Run Kansa Standard inside an unmodified Validation Bench v0.1 task."""

import json
import os
import re
import shlex
import time
from collections import Counter
from pathlib import Path
from typing import Literal

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent
from harbor.agents.options import InstalledAgentOptions
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext, ModelUsage
from harbor.models.trial.result import AgentInfo
from pydantic import field_validator
from validation_bench.agents import write_review
from validation_bench.output import BASE_TAG, REPO_DIR, ReviewInfraError, normalize, task_coordinates

from lab.validation import unique_fields, validated_comments

BINARY = "/installed-agent/kansa"
WORK = "/tmp/kansa-review"
LAUNCH_LINE = re.compile(
    r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\s+"
    r"(?:INFO (?:running primary review repo=\"[^\"]*\" pr=\d+ sha=[0-9a-f]+ model=(\S+)|"
    r"checking proposals against the source candidates=\d+ model=(\S+))|"
    r"WARN codex flagged possible cybersecurity risk; retrying with neutral framing model=(\S+) attempt=\d+)\s*$"
)


def kansa_launches(stderr: str) -> Counter[str]:
    counts: Counter[str] = Counter()
    for line in stderr.splitlines():
        match = LAUNCH_LINE.match(line)
        if match:
            counts[next(group for group in match.groups() if group is not None)] += 1
    return counts


class KansaOptions(InstalledAgentOptions):
    reasoning_effort: Literal["low", "medium", "high", "xhigh"] = "high"
    adaptive_effort: bool = True
    judge_model: str | None = None
    disable_web_search: Literal[True] = True

    @field_validator("judge_model")
    @classmethod
    def explicit_verifier(cls, value: str | None) -> str | None:
        if value is not None and (value.strip() in ("", "default") or any(c.isspace() for c in value)):
            raise ValueError("Specify an explicit judge_model or omit it for a single pass")
        return value


class KansaReviewer(BaseInstalledAgent):
    options_model = KansaOptions
    options: KansaOptions
    capabilities = AgentCapabilities(reasoning_effort=True, native_web_tools=True)

    @staticmethod
    def name() -> str:
        return "kansa"

    @classmethod
    def check_model_credentials(cls, connection, *, kwargs, env, explicit_env=None):
        if not env.get("OPENAI_API_KEY"):
            raise ValueError("Kansa requires OPENAI_API_KEY")

    def to_agent_info(self) -> AgentInfo:
        label = f"kansa-standard-{self.options.reasoning_effort}"
        if self.options.adaptive_effort:
            label += "-adaptive"
        if self.options.judge_model:
            label += f"-empty-{self.options.judge_model}"
        return super().to_agent_info().model_copy(update={"name": f"{label}@{self.model_name}"})

    async def install(self, environment: BaseEnvironment) -> None:
        # The task's allowlist only permits model APIs. Build once on the host.
        binary = Path(os.environ["KANSA_BIN"]).resolve(strict=True)
        await environment.upload_file(binary, BINARY)
        meter = "/installed-agent/counted-codex"
        await environment.upload_file(Path(__file__).with_name("counted-codex"), meter)
        await self.exec_as_root(environment, f"chmod 755 {BINARY} {meter}")
        result = await self.exec_as_agent(environment, f"{BINARY} --version && sha256sum {BINARY} && codex --version")
        (self.logs_dir / "versions.txt").write_text(result.stdout)
        self._version = result.stdout.splitlines()[0].removeprefix("kansa ")

    def config(self) -> str:
        provider, model = self._parse_model_name(self.model_name or "")
        if provider != "openai" or not model or model == "default" or any(c.isspace() for c in model):
            raise ValueError("Use -m openai/<codex-model> for Kansa")
        config = f"""[github]
owners = ["benchmark"]
gh_bin = "disabled"
max_diff_bytes = 0
[reviewer]
backend = "codex"
bin = "counted-codex"
model = {json.dumps(model)}
effort = "{self.options.reasoning_effort}"
adaptive_effort = {json.dumps(self.options.adaptive_effort)}
timeout_secs = 900
"""
        if self.options.judge_model:
            config += f'judge_model = {json.dumps(self.options.judge_model)}\njudge_effort = "high"\n'
        return config

    async def record_usage(
        self,
        environment: BaseEnvironment,
        context: AgentContext,
        launched: Counter[str] | None,
    ) -> None:
        # Usage is optional. Never turn missing accounting data into a billable retry.
        try:
            script = Path(__file__).with_name("codex_usage.cjs")
            await environment.upload_file(script, f"{WORK}/usage.cjs")
            result = await self.exec_as_agent(environment, f"node {WORK}/usage.cjs", cwd=f"{WORK}/codex")
            usage = {}
            report = json.loads(result.stdout)
            launches = report["launches"]
            loose = report["loose"]
            for session in (*loose, *(row for launch in launches for row in launch["sessions"])):
                if session is None:
                    continue
                model, inputs, cached, outputs, _, _ = session
                counts = usage.setdefault(model, ModelUsage())
                counts.n_input_tokens += inputs
                counts.n_cache_tokens += cached
                counts.n_output_tokens += outputs
            if usage:
                context.model_usage = usage
            # Every launch recorded by Kansa must have its own isolated directory
            # containing only complete rollouts, including exactly one root rollout for that model.
            complete = (
                not report["incomplete"]
                and not loose
                and bool(launches)
                and all(
                    isinstance(launch["model"], str)
                    and launch["sessions"]
                    and all(row is not None and row[4] for row in launch["sessions"])
                    and sum(1 for row in launch["sessions"] if row[5] and row[0] == launch["model"]) == 1
                    for launch in launches
                )
            )
            if launched and complete and Counter(launch["model"] for launch in launches) == launched:
                context.n_input_tokens = sum(row.n_input_tokens for row in usage.values())
                context.n_cache_tokens = sum(row.n_cache_tokens for row in usage.values())
                context.n_output_tokens = sum(row.n_output_tokens for row in usage.values())
        except Exception:
            self.logger.warning("Codex token totals unavailable for this trial")

    async def run(self, instruction: str, environment: BaseEnvironment, context: AgentContext) -> None:
        started = time.monotonic()
        attempted = False
        launched: Counter[str] | None = None
        try:
            task = task_coordinates(instruction)
            # The PR base tip is for the grader. Kansa checks the tagged merge base.
            pr = {k: task[k] for k in ("repo", "pr", "title", "description", "head_sha", "merge_base_sha")}
            key = self._get_env("OPENAI_API_KEY")
            if not key:
                raise ValueError("Kansa requires OPENAI_API_KEY")
            # Kansa checks the common ancestor, which can still match when the tag moves.
            tag = f"refs/tags/{BASE_TAG}"
            base = await self.exec_as_agent(
                environment, f"git --no-replace-objects rev-parse --verify {tag}^{{commit}}", cwd=REPO_DIR,
            )
            if base.stdout.strip() != pr["merge_base_sha"]:
                raise ValueError("Task base tag does not match the pinned merge base")
            # Permit parent-only shallow grafts, but reject replacements that alter trees or blobs.
            replaces = await self.exec_as_agent(
                environment,
                "git for-each-ref --format='%(refname) %(objectname)' refs/replace",
                cwd=REPO_DIR,
            )
            for line in replaces.stdout.splitlines():
                parts = line.split(" ")
                if len(parts) != 2 or not parts[0].startswith("refs/replace/"):
                    raise ValueError("Unsupported Git replacement ref")
                orig = parts[0].removeprefix("refs/replace/")
                repl = parts[1]
                if not re.fullmatch(r"[0-9a-f]{40}", orig) or not re.fullmatch(r"[0-9a-f]{40}", repl):
                    raise ValueError("Unsupported Git replacement ref")
                trees = await self.exec_as_agent(
                    environment,
                    f"git --no-replace-objects cat-file -t {orig} "
                    f"&& git --no-replace-objects cat-file -t {repl} "
                    f"&& git --no-replace-objects rev-parse --verify {orig}^{{tree}} "
                    f"&& git --no-replace-objects rev-parse --verify {repl}^{{tree}}",
                    cwd=REPO_DIR,
                )
                lines = trees.stdout.splitlines()
                if len(lines) != 4 or lines[0] != "commit" or lines[1] != "commit" or lines[2] != lines[3]:
                    raise ValueError("Git replacement ref alters snapshot contents")
            await self.exec_as_agent(environment, f"mkdir -m 700 {WORK} && mkdir {WORK}/codex")
            for name, content in (("pr.json", json.dumps(pr)), ("kansa.toml", self.config())):
                path = self.logs_dir / name
                path.write_text(content)
                await environment.upload_file(path, f"{WORK}/{name}")

            attempted = True
            run_result = await self.exec_as_agent(
                environment,
                f"""printf '%s\\n' 'web_search = "disabled"' > {WORK}/codex/config.toml && """
                f'PATH=/installed-agent:"$PATH" {BINARY} --config {WORK}/kansa.toml check --mode standard --base {shlex.quote(pr["merge_base_sha"])} '
                f"--repo {shlex.quote(pr['repo'])} --pr-context {WORK}/pr.json --json > {WORK}/decision.json",
                cwd=REPO_DIR,
                env={
                    "CODEX_HOME": f"{WORK}/codex",
                    "CODEX_API_KEY": key,
                    "RUST_LOG": "kansa=info",
                    "NO_COLOR": "1",
                },
            )
            launched = kansa_launches(run_result.stderr or "")
            path = self.logs_dir / "decision.json"
            await environment.download_file(f"{WORK}/decision.json", path)
            decision = json.loads(path.read_bytes(), object_pairs_hook=unique_fields)
            rows = validated_comments(decision, pr, "standard")
            await write_review(self, environment, task, started, normalize({"comments": rows}))
        except Exception as error:
            raise ReviewInfraError(f"Kansa did not produce a usable review: {error}") from error
        finally:
            if attempted:
                await self.record_usage(environment, context, launched)
