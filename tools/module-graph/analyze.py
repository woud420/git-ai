"""Emit a deterministic, source-backed module graph for one Git AI src tree."""
import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from collections import Counter, defaultdict, deque
from pathlib import Path, PurePosixPath

TOOL = Path(__file__).resolve().parent


def scan(src):
    command = ["cargo", "run", "--quiet", "--locked", "--manifest-path",
               str(TOOL / "Cargo.toml"), "--", str(src)]
    facts = {}
    with subprocess.Popen(command, stdout=subprocess.PIPE, encoding="utf-8") as child:
        for line in child.stdout:
            record = json.loads(line)
            facts[record["file"]] = record
        if child.wait():
            raise RuntimeError("Rust source scan failed")
    if "src/lib.rs" not in facts:
        raise ValueError("Expected the Git AI src tree with lib.rs")
    return facts


def classify(guards):
    for guard in guards:
        if guard == "test" or re.search(r"\btest\b", re.sub(r"not\s*\(\s*test\s*\)", "", guard)):
            return "test"
    if "binary" in guards:
        return "binary"
    return "conditional" if guards else "production"


def child_paths(file, item):
    path = PurePosixPath(file)
    directory = path.parent
    if item["hint"]:
        yield os.path.normpath(str(directory.joinpath(*item["scope"], item["hint"]))).replace("\\", "/")
        return
    if path.stem not in {"lib", "main", "mod"}:
        directory /= path.stem
    stem = directory.joinpath(*item["scope"], item["path"])
    yield str(stem.with_suffix(".rs"))
    yield str(stem / "mod.rs")


def index(files):
    queue = deque([("src/lib.rs", ("crate",), [])])
    for file in sorted(files):
        if file == "src/main.rs" or re.fullmatch(r"src/bin/[^/]+\.rs", file):
            queue.append((file, (file,), ["binary"]))
    modules, definitions, references = {}, defaultdict(list), []
    missing, generated, macros = [], [], []
    while queue:
        file, namespace, inherited = queue.popleft()
        if file in modules:
            missing.append({"file": file, "path": "::".join(namespace), "reason": "multiple mounts"})
            continue
        guards = sorted(set(inherited + files[file]["guards"]))
        modules[file] = {"namespace": "::".join(namespace), "guards": guards, "lane": classify(guards)}
        definitions[namespace].append((file, 1, guards, "module"))
        for item in files[file]["items"]:
            scope = namespace + tuple(item["scope"])
            name, kind = item["path"].replace("r#", ""), item["kind"]
            flags = sorted(set(guards + item["guards"]))
            source = {"file": file, "line": item["line"], "path": name, "guards": flags}
            if kind == "module":
                options = list(child_paths(file, item))
                matches = [target for target in options if target in files]
                if len(matches) == 1:
                    queue.append((matches[0], scope + (name,), flags))
                elif any("generated/" in path for path in options):
                    generated.append({**source, "paths": options})
                else:
                    missing.append({**source, "reason": "unresolved module", "paths": options})
            elif kind in {"inline", "declaration", "type"}:
                definitions[scope + (name,)].append((file, item["line"], flags, kind))
            elif kind == "macro":
                macros.append(source)
            else:
                references.append((scope, kind, source))
    return modules, definitions, references, missing, generated, macros


def absolute(scope, parts, definitions):
    if parts[0] == "git_ai":
        return ("crate",) + parts[1:]
    if parts[0] == "crate":
        return scope[:1] + parts[1:]
    if parts[0] == "self":
        return scope + parts[1:]
    if parts[0] == "super":
        while parts and parts[0] == "super" and len(scope) > 1:
            scope, parts = scope[:-1], parts[1:]
        return scope + parts
    if scope + parts[:1] in definitions:
        return scope + parts
    return None


def area(file):
    parts = file.removeprefix("src/").removesuffix(".rs").split("/")
    return "/".join(parts[:2] if parts[0] == "operations" else parts[:1])


def resolve(definitions, references, unresolved):
    edges = []
    skipped = Counter()
    for scope, kind, source in references:
        path = absolute(scope, tuple(source["path"].split("::")), definitions)
        if path is None:
            skipped["external_or_unqualified"] += 1
            continue
        if "*" in path:
            unresolved.append({**source, "reason": "glob"})
            continue
        # An associated item can prove a reference to its declared type.
        # A matched directory prefix alone never proves a missing symbol.
        found = definitions.get(path, [])
        direct = bool(found)
        if not found and kind == "path":
            found = [d for d in definitions.get(path[:-1], []) if d[3] == "type"]
        if len(found) != 1:
            unresolved.append({**source, "reason": "ambiguous" if found else "not declared"})
            continue
        target, line, flags, _ = found[0]
        file = source["file"]
        if file == target:
            skipped["same_file"] += 1
            continue
        guards = sorted(set(source["guards"] + flags))
        lane = classify(guards)
        if kind == "reexport" and lane == "production":
            lane = "reexport"
        edges.append({**source, "kind": kind, "guards": guards, "lane": lane,
                      "target": target, "target_line": line,
                      "reference": "direct" if direct else "declared type",
                      "boundary": "within" if area(file) == area(target) else "cross"})
    return edges, skipped


def components(graph):
    """Kosaraju traversal over unique directed file pairs."""
    reverse = {node: [] for node in graph}
    for node, neighbors in graph.items():
        for target in neighbors:
            reverse[target].append(node)
    visited, order = set(), []
    for root in graph:
        if root in visited:
            continue
        visited.add(root)
        stack = [(root, iter(graph[root]))]
        while stack:
            node, remaining = stack[-1]
            neighbor = next(remaining, None)
            if neighbor is None:
                order.append(node)
                stack.pop()
            elif neighbor not in visited:
                visited.add(neighbor)
                stack.append((neighbor, iter(graph[neighbor])))
    visited.clear()
    for root in reversed(order):
        if root not in visited:
            group, stack = set(), [root]
            while stack:
                node = stack.pop()
                if node in visited:
                    continue
                group.add(node)
                visited.add(node)
                stack.extend(reverse[node])
            if len(group) > 1:
                yield sorted(group)


def example_path(graph, members):
    root, group = members[0], set(members)
    queue, seen = deque([[root]]), {root}
    while queue:
        path = queue.popleft()
        for neighbor in graph[path[-1]]:
            if neighbor == root:
                return path + [root]
            if neighbor in group and neighbor not in seen:
                seen.add(neighbor)
                queue.append(path + [neighbor])
    raise ValueError("SCC has no return path")


def summarize(modules, edges):
    graph = {file: set() for file in sorted(modules) if modules[file]["lane"] == "production"}
    evidence = defaultdict(list)
    for edge in edges:
        if edge["lane"] == "production":
            pair = (edge["file"], edge["target"])
            graph[pair[0]].add(pair[1])
            evidence[pair].append(edge)
    graph = {node: sorted(targets) for node, targets in graph.items()}
    fan_in = Counter(target for _, target in evidence)
    cycles = []
    for members in sorted(components(graph)):
        path = example_path(graph, members)
        areas = sorted({area(node) for node in members})
        pairs = list(zip(path, path[1:]))
        cuts = sorted(pairs, key=lambda p: (area(p[0]) == area(p[1]), len(evidence[p]), p))
        cycles.append({"members": members, "path": path, "areas": areas,
                       "cut_candidates": [evidence[p][0] for p in cuts[:2]]})
    count = len(evidence)
    return {"production_modules": len(graph), "unique_pairs": count,
            "cyclic_modules": sum(len(c["members"]) for c in cycles),
            "scc_count": len(cycles), "largest": max((len(c["members"]) for c in cycles), default=0),
            "max_fan_in": max(fan_in.values(), default=0),
            "cross_pairs": sum(area(a) != area(b) for a, b in evidence)}, cycles, {
                node: fan_in[node] for node in graph
            }


def digest(src, files):
    result = hashlib.sha256()
    for name in sorted(files):
        result.update(name.encode() + b"\0")
        result.update(hashlib.sha256((src / name.removeprefix("src/")).read_bytes()).digest())
    return result.hexdigest()


def analyze(src):
    files = scan(src)
    modules, definitions, refs, unresolved, generated, macros = index(files)
    edges, skipped = resolve(definitions, refs, unresolved)
    totals, cycles, fan_in = summarize(modules, edges)
    coverage = {"rust_files": len(files), "attached": len(modules),
                "unattached": sorted(set(files) - set(modules)),
                "module_lanes": dict(Counter(m["lane"] for m in modules.values())),
                "reference_lanes": dict(Counter(e["lane"] for e in edges)),
                "excluded": dict(skipped)}
    # A sensitivity check for older reports that mixed test and production code.
    # Never use this union to select refactor candidates.
    combined, _, _ = summarize(
        {file: {"lane": "production"} for file in modules},
        (dict(edge, lane="production") for edge in edges),
    )
    combined["attached_modules"] = combined.pop("production_modules")
    return {"schema": 1, "source_sha256": digest(src, files), "coverage": coverage,
            "all_lanes": combined, "modules": modules, "edges": edges,
            "summary": totals, "cycles": cycles, "fan_in": fan_in,
            "unresolved": unresolved, "generated": generated, "macros": macros}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("src", type=Path, nargs="?", default=TOOL.parents[1] / "src")
    args = parser.parse_args()
    json.dump(analyze(args.src), sys.stdout, sort_keys=True, separators=(",", ":"))
    print()
