"""Qwen3.8 tokenizer + chat template + the server's literal handling, for the WSP scripts. Run with the Strata venv."""
import json, sys, os
from pathlib import Path
SRC = Path(os.environ.get('STRATA_SOURCE', str(Path.home() / 'src/Strata-0.2.11'))).expanduser()
sys.path.insert(0, str(SRC)); sys.path.insert(0, str(SRC / 'tools'))
import strata_tokenizer as ST
from serve import frontend as FE
PACK = Path(os.environ.get('STRATA_PACK', str(Path.home() / '.local/share/strata/packs/unsloth-ud-iq4_xs-v31'))).expanduser()
def load():
    td = PACK / 'tokenizer'
    if not (td / 'vocab.json').is_file():
        raise FileNotFoundError(f'Qwen v31 tokenizer not found: {td}; set STRATA_PACK to the installed pack')
    vocab = json.loads((td / 'vocab.json').read_text(encoding='utf-8'))
    toks = [None] * len(vocab)
    for t, i in vocab.items():
        toks[i] = t
    tcfg = json.loads((td / 'tokenizer.json').read_text(encoding='utf-8')) if (td / 'tokenizer.json').exists() else {}
    tok = ST.Tokenizer(toks, (td / 'merges.txt').read_text(encoding='utf-8').split('\n'),
                       json.loads((td / 'token_type.json').read_text()), tcfg.get('pre') or 'qwen35', tcfg.get('special_ids') or None)
    tpl = td / 'chat_template.jinja'
    template = FE.ChatTemplate(tpl if tpl.exists() else SRC / 'serve/chat_template.jinja')
    return tok, template
def clean(messages):
    out = []
    for m in messages:
        m = {k: v for k, v in m.items() if not k.startswith('_')}
        c = m.get('content')
        if c is not None and not isinstance(c, (str, list)):
            m['content'] = json.dumps(c, ensure_ascii=False)
        if m.get('tool_calls'):
            tc = []
            for c in m['tool_calls']:
                f = dict(c['function'])
                if isinstance(f.get('arguments'), str):
                    f['arguments'] = json.loads(f['arguments'] or '{}')
                tc.append({**c, 'function': f})
            m['tool_calls'] = tc
        out.append(m)
    return out
def render(template, messages, tools, gen=True, effort=None):
    kw = {}
    if effort == 'none':
        kw['enable_thinking'] = False
    elif effort:
        kw['reasoning_effort'] = effort
    marked, mtools, changed = FE.mark_think_literals(clean(messages), tools, FE.LITERAL_TAGS)
    prompt = template.render(marked, mtools, add_generation_prompt=gen, **kw)
    plain = ()
    if changed:
        prompt, plain = FE.unmark_think_literals(prompt, FE.LITERAL_TAGS)
    return prompt, plain
def encode(tok, prompt, plain=()):
    return tok.encode(prompt, parse_special=True, plain=plain) if plain else tok.encode(prompt, parse_special=True)
