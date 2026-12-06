"""OpenAI-compatible embeddings for NexBot Core, served on the Mac (Qwen3-Embedding-0.6B on Apple GPU).

  POST /v1/embeddings | /embeddings   {model?, input: str | [str], dimensions?, encoding_format?: "float"}
       -> {object: "list", data: [{object: "embedding", index, embedding}], model, usage: {prompt_tokens, total_tokens}}
  GET  /health, /info

Only clients in EMBED_ALLOW may call (loopback by default; the service also binds to 127.0.0.1). Texts are encoded one
at a time by a single worker that always takes the next text of the request with the fewest tokens left, so a one-line
recall query waits for at most one text of a background batch. Each text is encoded alone, without padding, and pooled
on its last token (the tokenizer appends <|endoftext|>); vectors are unit length. `dimensions` below the native size
truncates and renormalizes (the model is trained for it); above it is an error. Text content is never logged.
"""
from __future__ import annotations

import asyncio
import itertools
import logging
import os
import time
from concurrent.futures import ThreadPoolExecutor

import torch
import torch.nn.functional as F
from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse
from transformers import AutoModel, AutoTokenizer

MODEL_DIR = os.environ.get("EMBED_MODEL_DIR", os.path.join(os.path.dirname(os.path.abspath(__file__)), "model"))
MODEL_ID = os.environ.get("EMBED_MODEL_ID", "Qwen/Qwen3-Embedding-0.6B")
MAX_TOKENS = int(os.environ.get("EMBED_MAX_TOKENS", "2048"))   # per text, end token included
MAX_TEXTS = int(os.environ.get("EMBED_MAX_TEXTS", "64"))        # per request
ALLOW = {a.strip() for a in os.environ.get("EMBED_ALLOW", "127.0.0.1,::1").split(",") if a.strip()}

logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
log = logging.getLogger("nex-embed")

device = "mps" if torch.backends.mps.is_available() else "cpu"
dtype = torch.float16 if device == "mps" else torch.float32
tokenizer = AutoTokenizer.from_pretrained(MODEL_DIR)
model = AutoModel.from_pretrained(MODEL_DIR, dtype=dtype).to(device).eval()
NATIVE = int(model.config.hidden_size)
END = tokenizer.pad_token_id  # <|endoftext|>, which the tokenizer appends and the model pools on
executor = ThreadPoolExecutor(max_workers=1)
app = FastAPI()


def _ids(text: str) -> list[int]:
    ids = tokenizer(text, truncation=True, max_length=MAX_TOKENS)["input_ids"]
    if not ids or ids[-1] != END:  # truncation kept the end token in every case seen; never pool on a cut word
        ids = ids[: MAX_TOKENS - 1] + [END]
    return ids


@torch.inference_mode()
def _encode(ids: list[int]) -> torch.Tensor:
    hidden = model(input_ids=torch.tensor([ids], device=device)).last_hidden_state[:, -1].float()
    return F.normalize(hidden, dim=-1)[0].cpu()


class Job:
    def __init__(self, texts: list[list[int]]):
        self.texts = texts
        self.vectors: list[torch.Tensor | None] = [None] * len(texts)
        self.next = 0
        self.left = sum(len(t) for t in texts)
        self.done = asyncio.get_running_loop().create_future()
        self.order = next(_seq)
        self.queued = time.perf_counter()


_seq = itertools.count()
_jobs: list[Job] = []
_wake: asyncio.Event | None = None


async def _worker():
    loop = asyncio.get_running_loop()
    while True:
        while not _jobs:
            _wake.clear()
            await _wake.wait()
        job = min(_jobs, key=lambda j: (j.left, j.order))
        ids = job.texts[job.next]
        try:
            vector = await loop.run_in_executor(executor, _encode, ids)
        except Exception as error:  # a failed forward fails its request, not the service
            _jobs.remove(job)
            if not job.done.done():
                job.done.set_exception(error)
            continue
        job.vectors[job.next] = vector
        job.next += 1
        job.left -= len(ids)
        if job.next == len(job.texts):
            _jobs.remove(job)
            if not job.done.done():
                job.done.set_result(job.vectors)


@app.on_event("startup")
async def _start():
    global _wake
    _wake = asyncio.Event()
    asyncio.get_running_loop().run_in_executor(executor, _encode, _ids("warm up"))
    asyncio.create_task(_worker())
    log.info("ready: %s on %s (%s), dims=%d, max_tokens=%d, allow=%s", MODEL_ID, device, dtype, NATIVE, MAX_TOKENS, ",".join(sorted(ALLOW)))


@app.middleware("http")
async def _guard(request: Request, call_next):
    host = request.client.host if request.client else ""
    if host not in ALLOW:
        return JSONResponse({"error": {"message": "forbidden"}}, status_code=403)
    return await call_next(request)


@app.get("/health")
async def health():
    return {"ok": True, "model": MODEL_ID, "device": device, "dims": NATIVE, "queued": len(_jobs)}


@app.get("/info")
async def info():
    return {"model": MODEL_ID, "dims": NATIVE, "max_tokens": MAX_TOKENS, "max_texts": MAX_TEXTS, "device": device, "dtype": str(dtype)}


def _bad(message: str, status: int = 400):
    return JSONResponse({"error": {"message": message, "type": "invalid_request_error"}}, status_code=status)


@app.post("/v1/embeddings")
@app.post("/embeddings")
async def embeddings(request: Request):
    try:
        body = await request.json()
    except Exception:
        return _bad("body must be JSON")
    raw = body.get("input") if isinstance(body, dict) else None
    texts = [raw] if isinstance(raw, str) else raw
    if not isinstance(texts, list) or not texts or not all(isinstance(t, str) for t in texts):
        return _bad("input must be a string or a non-empty list of strings")
    if len(texts) > MAX_TEXTS:
        return _bad(f"at most {MAX_TEXTS} inputs per request", 413)
    if body.get("encoding_format", "float") != "float":
        return _bad("only encoding_format=float is supported")
    dims = body.get("dimensions")
    if dims is not None and (not isinstance(dims, int) or isinstance(dims, bool) or dims < 32 or dims > NATIVE):
        return _bad(f"dimensions must be an integer from 32 to {NATIVE}")
    ids = [_ids(t) for t in texts]
    job = Job(ids)
    _jobs.append(job)
    _wake.set()
    started = time.perf_counter()
    try:
        vectors = await job.done
    except Exception as error:
        log.error("encode failed n=%d: %s", len(texts), type(error).__name__)
        return _bad("embedding failed", 500)
    if dims and dims < NATIVE:
        vectors = [F.normalize(v[:dims], dim=-1) for v in vectors]
    tokens = sum(len(t) for t in ids)
    log.info("embed n=%d tokens=%d ms=%d", len(texts), tokens, int((time.perf_counter() - started) * 1000))
    return {
        "object": "list",
        "model": MODEL_ID,
        "data": [{"object": "embedding", "index": i, "embedding": [round(float(x), 7) for x in v.tolist()]} for i, v in enumerate(vectors)],
        "usage": {"prompt_tokens": tokens, "total_tokens": tokens},
    }
