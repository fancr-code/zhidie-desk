#!/usr/bin/env python3
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys


PRIVATE_NAMES = ('zhidie_' + 't3', 'zhidie_' + 'bridge')
PRIVATE_FLAG = '--zhidie' + '-t3'
BRAND = 'tailscale'
INSTALLER = 'res/zhidie/lan-linux/install.sh'
# Before this script existed, these two files spelled the flag out as the pattern they searched for.
LEGACY_GUARDS = ('.github/workflows/zhidie-build.yml', 'res/zhidie/local_check.ps1')
DART_TOKEN = re.compile(r'''//[^\n]*|/\*|[{}]|r?(?:"""|\x27\x27\x27|"|\x27)''')
COMMENT_TOKEN = re.compile(r'/\*|\*/')
SHELL_WORD = r'''(?:'[^']*'|"(?:\\.|[^"\\])*"|[^\s;|&<>#'"\\]+)'''
SHELL_OUTPUT = re.compile(
    rf'(?:^|&&|\|\||;|\|)[ \t]*(?:die|echo|printf)[ \t]+((?:{SHELL_WORD}[ \t]*)+)',
    re.MULTILINE,
)
SHELL_ASSIGN = re.compile(rf'^\s*(\w+)=({SHELL_WORD})[ \t]*$', re.MULTILINE)


def git(*args, okay=(0,)):
    result = subprocess.run(['git', *args], stdout=subprocess.PIPE)
    if result.returncode not in okay:
        raise RuntimeError(f'git {args[0]} exited with {result.returncode}')
    return result.stdout


def paths(output):
    return [os.fsdecode(path) for path in output.split(b'\0') if path]


def forbidden_name(path):
    return any(part in Path(path).name.lower() for part in PRIVATE_NAMES)


def dart_literals(source):
    def scan_string(token, pos):
        quote = token.lstrip('r')
        if token != quote:
            end = source.find(quote, pos)
            if end >= 0:
                yield source[pos:end]
                return end + len(quote)
            return len(source)
        end_pattern = re.compile(r'\\[\s\S]|\$\{|\$\w+|' + re.escape(quote))
        start = pos
        while end := end_pattern.search(source, pos):
            pos = end.end()
            if end[0] == quote:
                yield source[start:end.start()]
                return pos
            if end[0].startswith('$'):
                yield source[start:end.start()]
                if end[0] == '${':
                    pos = yield from scan_code(pos, depth=1)
                start = pos
        return len(source)

    def scan_code(pos, depth=0):
        while match := DART_TOKEN.search(source, pos):
            token, pos = match[0], match.end()
            if token == '/*':
                comment_depth = 1
                while comment_depth and (end := COMMENT_TOKEN.search(source, pos)):
                    comment_depth += 1 if end[0] == '/*' else -1
                    pos = end.end()
                if comment_depth:
                    return len(source)
            elif token in '{}':
                if depth:
                    depth += 1 if token == '{' else -1
                    if not depth:
                        return pos
            elif not token.startswith('//'):
                pos = yield from scan_string(token, pos)
        return len(source)

    yield from scan_code(0)


def installer_outputs(source):
    source = re.sub(r'\\\r?\n[ \t]*', ' ', source)
    source = re.sub(r'^[ \t]*#[^\n]*', '', source, flags=re.MULTILINE)
    variables = dict(SHELL_ASSIGN.findall(source))
    for match in SHELL_OUTPUT.finditer(source):
        yield re.sub(r'\$(?:\{(\w+)\}|(\w+))',
                     lambda var: variables.get(var[1] or var[2], var[0]), match[1])


def check_source(tree=None, history=False):
    # history=True checks an older commit on its way to the public remote: private code must
    # not be in it, but customer wording and the old guards' own pattern are only judged at the tip.
    tracked = paths(git('ls-tree', '-r', '-z', '--name-only', tree) if tree
                    else git('ls-files', '-z'))
    problems = [f'{path}: private filename' for path in tracked if forbidden_name(path)]
    hits = paths(git('grep', '-a', '-ilzF', '-e', PRIVATE_FLAG, *([tree] if tree else []),
                     '--', okay=(0, 1)))
    for hit in hits:
        path = hit.split(':', 1)[1] if tree else hit
        if history and path in LEGACY_GUARDS:
            continue
        problems.append(f'{path}: private command-line flag')
    if history:
        return problems
    for path in tracked:
        if path == INSTALLER:
            literals = installer_outputs
        elif path.startswith('flutter/lib/zhidie/') and path.endswith('.dart'):
            literals = dart_literals
        else:
            continue
        if tree:
            source = git('cat-file', 'blob', f'{tree}:{path}').decode('utf-8')
        else:
            if not Path(path).exists():
                continue
            source = Path(path).read_text(encoding='utf-8')
        if any(BRAND in literal.lower() for literal in literals(source)):
            problems.append(f'{path}: upstream brand in customer text')
    return problems


def check_package(directory):
    if not directory.is_dir():
        raise RuntimeError(f'Package input directory not found: {directory}')
    for path in directory.rglob('*'):
        if path.is_symlink() or forbidden_name(path):
            yield f'{path}: unexpected package path'
        elif path.is_file() and PRIVATE_FLAG.encode() in path.read_bytes().lower():
            yield f'{path}: private command-line flag in package input'


def check_push(remote, updates):
    trees = set()
    for update in updates:
        _, local, _, previous = update.split()
        if not local.strip('0'):
            continue
        revision = [local, '--not', f'--remotes={remote}']
        if previous.strip('0') and subprocess.run(
                ['git', 'cat-file', '-e', previous], stderr=subprocess.DEVNULL
        ).returncode == 0:
            revision.append(previous)
        commits = git('rev-list', *revision).decode().splitlines()
        for commit in dict.fromkeys([local, *commits]):
            tree = git('rev-parse', '--verify', f'{commit}^{{tree}}').decode().strip()
            if tree in trees:
                continue
            trees.add(tree)
            problems = check_source(tree, history=commit != local)
            if problems:
                return [f'{commit}: {problem}' for problem in problems]
    return []


def main():
    parser = argparse.ArgumentParser()
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--pre-push', metavar='REMOTE')
    mode.add_argument('--package-dir', type=Path)
    args = parser.parse_args()
    if args.package_dir:
        problems = list(check_package(args.package_dir))
    elif args.pre_push:
        problems = check_push(args.pre_push, sys.stdin)
    else:
        problems = check_source()
    if problems:
        print('\n'.join(problems), file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, RuntimeError, UnicodeError, ValueError) as error:
        sys.exit(f'Source boundary check failed: {error}')
