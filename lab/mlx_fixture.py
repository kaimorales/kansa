"""Optional tiny-repository backend for the Python fixtures. Requires MLX LM and local weights."""
import os
import sys
from pathlib import Path

os.environ["HF_HUB_OFFLINE"] = "1"
from mlx_lm import generate, load

weights, prompt_path, schema_path = sys.argv[1:]
if not Path(weights).is_dir():
    raise SystemExit("Expected a local MLX model directory")
prompt = Path(prompt_path).read_text() + "\nSchema\n" + Path(schema_path).read_text()
prompt += "\n.verdict/pr.diff\n" + Path(".verdict/pr.diff").read_text()
for file in sorted(Path(".").rglob("*.py")):
    if file.is_symlink() or not file.resolve().is_relative_to(Path.cwd()):
        raise SystemExit("Fixture sources cannot be symlinks")
    if file.stat().st_size > 32768 or len(prompt) > 65536:
        raise SystemExit("Use this example only on the tiny lab repositories")
    prompt += "\n" + str(file) + "\n" + file.read_text()
model, tokenizer = load(weights)
text = tokenizer.apply_chat_template(
    [{"role": "user", "content": prompt + "\nRespond with just the review JSON."}],
    add_generation_prompt=True, enable_thinking=False, tokenize=False,
)
print(generate(model, tokenizer, prompt=text, max_tokens=1500, verbose=False))
