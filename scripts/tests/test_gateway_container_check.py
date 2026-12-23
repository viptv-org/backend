#!/usr/bin/env python3
"""Test gateway fixture image cleanup with a fake Docker executable, not a daemon."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / 'check-gateway-container.sh'
DOCKERFILE = REPO / 'gateway-fixture.Dockerfile'
BASH = shutil.which('bash')

FAKE_DOCKER = r'''#!{python}
import fcntl
import fnmatch
import hashlib
import json
import os
import pathlib
import sys
import time

state_path = os.environ['FAKE_DOCKER_STATE']
lock_path = state_path + '.lock'
stage_key = 'tech.syek.viptv.fixture.stage'
stage_value = 'build'


def read_state():
    with open(state_path) as f:
        return json.load(f)


def write_state(state):
    tmp = state_path + '.tmp'
    with open(tmp, 'w') as f:
        json.dump(state, f)
    os.replace(tmp, state_path)


def locked(fn):
    with open(lock_path, 'w') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        state = read_state()
        out, err, code = fn(state)
        write_state(state)
    return out, err, code


def mutate(fn):
    out, err, code = locked(fn)
    if out:
        print(out, end='')
    if err:
        print(err, end='', file=sys.stderr)
    sys.exit(code)


def resolve(state, ref):
    if ref in state['tags']:
        return state['images'].get(state['tags'][ref])
    if ref in state['images']:
        return state['images'][ref]
    want = ref[7:] if ref.startswith('sha256:') else ref
    matches = [img for iid, img in state['images'].items()
               if (iid[7:] if iid.startswith('sha256:') else iid).startswith(want)]
    return matches[0] if len(matches) == 1 else None


def new_image(state, tags=(), labels=None, parent=None):
    state['seq'] += 1
    iid = 'sha256:' + hashlib.sha256(f"image-{state['seq']}".encode()).hexdigest()
    created = time.strftime('%Y-%m-%dT%H:%M:%S.000000000Z', time.gmtime(state['clock']))
    state['clock'] += 5
    img = {'id': iid, 'tags': list(tags), 'labels': dict(labels or {}),
           'created': created, 'parent': parent}
    state['images'][iid] = img
    for tag in img['tags']:
        state['tags'][tag] = iid
    return img


def in_use(state, img):
    return any(c['image_id'] == img['id'] for c in state['containers'].values())


def delete_image(state, img):
    for tag in list(img['tags']):
        if state['tags'].get(tag) == img['id']:
            del state['tags'][tag]
    del state['images'][img['id']]


def add_tag(state, img, tag):
    for other in state['images'].values():
        if tag in other['tags']:
            other['tags'].remove(tag)
    if tag not in img['tags']:
        img['tags'].append(tag)
    state['tags'][tag] = img['id']


def parse_filters(args):
    all_flag = False
    filters = []
    fmt = ''
    i = 0
    while i < len(args):
        arg = args[i]
        if arg in ('--all', '-a'):
            all_flag = True
        elif arg in ('--filter', '-f'):
            filters.append(args[i + 1])
            i += 1
        elif arg == '--format':
            fmt = args[i + 1]
            i += 1
        else:
            raise AssertionError('unexpected image ls argument: ' + arg)
        i += 1
    return all_flag, filters, fmt


def image_ls(args):
    all_flag, filters, fmt = parse_filters(args[2:])

    def run(state):
        lines = []
        if any(f.startswith('reference=') for f in filters):
            pattern = next(f.split('=', 1)[1] for f in filters if f.startswith('reference='))
            for tag, iid in state['tags'].items():
                if fnmatch.fnmatchcase(tag, pattern):
                    img = state['images'][iid]
                    if '{{.ID}}' in fmt:
                        lines.append(img['id'][7:19])
                    else:
                        lines.append(tag)
        else:
            key = value = None
            for f in filters:
                if f.startswith('label='):
                    spec = f.split('=', 1)[1]
                    if '=' in spec:
                        key, value = spec.split('=', 1)
                    else:
                        key = spec
            for img in state['images'].values():
                if not all_flag and not img['tags']:
                    continue
                if key is not None and (key not in img['labels'] or (value is not None and img['labels'][key] != value)):
                    continue
                for tag in (img['tags'] or ['<none>:<none>']):
                    if '{{.ID}}' in fmt:
                        lines.append(img['id'][7:19])
                    else:
                        lines.append(tag)
        return '\n'.join(lines) + ('\n' if lines else ''), '', 0

    return run


def image_inspect(args):
    ref = args[2]
    fmt = args[4] if len(args) > 4 and args[3] == '--format' else ''
    if len(args) != 5 or args[3] != '--format':
        raise AssertionError('unexpected image inspect arguments: ' + repr(args))

    def run(state):
        img = resolve(state, ref)
        if img is None:
            return '', f'Error response from daemon: No such image: {ref}\n', 1
        if fmt == '{{.Id}}':
            return img['id'] + '\n', '', 0
        if fmt == '{{.Created}}':
            return img['created'] + '\n', '', 0
        if fmt == '{{.Parent}}':
            parent = img.get('parent')
            return (parent + '\n' if parent else ''), '', 0
        if fmt == '{{len .RepoTags}}':
            return str(len(img['tags'])) + '\n', '', 0
        needle = 'tech.syek.viptv.fixture.gateway-image'
        if 'Config.Labels' in fmt and needle in fmt:
            return img['labels'].get(needle, '') + '\n', '', 0
        raise AssertionError('unexpected image inspect format: ' + fmt)

    return run


def image_tag(args):
    src, dst = args[2], args[3]

    def run(state):
        img = resolve(state, src)
        if img is None:
            return '', f'Error response from daemon: No such image: {src}\n', 1
        add_tag(state, img, dst)
        return '', '', 0

    return run


def image_rm(args):
    refs = args[2:]
    if len(refs) != 1:
        raise AssertionError('unexpected image rm arguments: ' + repr(args))

    def run(state):
        ref = refs[0]
        if ref in state['tags']:
            img = state['images'][state['tags'][ref]]
            if len(img['tags']) > 1:
                img['tags'].remove(ref)
                del state['tags'][ref]
                return f'Untagged: {ref}\n', '', 0
            if in_use(state, img):
                return '', f'Error response from daemon: conflict: unable to delete {img["id"][7:19]} (must be forced) - image is being used by stopped container\n', 1
            delete_image(state, img)
            return f'Deleted: {img["id"]}\n', '', 0
        img = resolve(state, ref)
        if img is None:
            return '', f'Error response from daemon: No such image: {ref}\n', 1
        if img['tags']:
            return '', f'Error response from daemon: conflict: unable to delete {ref}\n', 1
        if in_use(state, img):
            return '', f'Error response from daemon: conflict: unable to delete {img["id"][7:19]} (must be forced) - image is being used by stopped container\n', 1
        if any(other['parent'] == img['id'] for other in state['images'].values()):
            return '', f'Error response from daemon: conflict: unable to delete {img["id"][7:19]} (cannot be forced) - image has dependent child images\n', 1
        delete_image(state, img)
        return f'Deleted: {img["id"]}\n', '', 0

    return run


def build_finish(args):
    tag = None
    build_args = {}
    i = 0
    while i < len(args):
        if args[i] == '--tag':
            tag = args[i + 1]
            i += 1
        elif args[i] == '--build-arg':
            key, value = args[i + 1].split('=', 1)
            build_args[key] = value
            i += 1
        i += 1
    if tag is None:
        raise AssertionError('build without --tag: ' + repr(args))

    def run(state):
        parent = None
        for _ in range(int(os.environ.get('FAKE_STAGE_IMAGES', '3'))):
            img = new_image(state, labels={stage_key: stage_value}, parent=parent)
            parent = img['id']
        if os.environ.get('FAKE_BUILD_FAIL') == '1':
            return '', 'fixture build failed\n', 1
        labels = {
            'tech.syek.viptv.fixture.backend': build_args.get('BACKEND_REVISION', ''),
            'tech.syek.viptv.fixture.gateway-image': build_args.get('GATEWAY_REVISION_IMAGE', ''),
        }
        parent = None
        gateway = resolve(state, build_args.get('GATEWAY_IMAGE', ''))
        if gateway is not None:
            parent = gateway['id']
        for _ in range(int(os.environ.get('FAKE_FINAL_INTERMEDIATES', '2'))):
            img = new_image(state, labels=labels, parent=parent)
            parent = img['id']
        previous = state['tags'].get(tag)
        if previous is not None:
            prev_img = state['images'][previous]
            if tag in prev_img['tags']:
                prev_img['tags'].remove(tag)
            del state['tags'][tag]
        new_image(state, tags=[tag], labels=labels, parent=parent)
        return '', '', 0

    return run


def docker_run(args):
    ref = args[-1]
    fail = os.environ.get('FAKE_TEST_FAIL') == '1'

    def run(state):
        img = resolve(state, ref)
        if img is None:
            return '', f'Unable to find image {ref} locally\n', 125
        state['seq'] += 1
        cid = hashlib.sha256(f"container-{state['seq']}".encode()).hexdigest()
        if fail:
            logs = 'isolated lifecycle failed\n'
            status = 1
        else:
            logs = ('test gateway::playback_tests::isolated_backend_gateway_real_media_lifecycle ... ok\n'
                    'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n')
            status = 0
        state['containers'][cid] = {'image_id': img['id'], 'logs': logs, 'status': status}
        return cid + '\n', '', 0

    return run


def container_wait(args):
    cid = args[1]

    def run(state):
        container = state['containers'].get(cid)
        if container is None:
            return '', f'Error response from daemon: No such container: {cid}\n', 1
        return str(container['status']) + '\n', '', 0

    return run


def container_logs(args):
    cid = args[1]

    def run(state):
        container = state['containers'].get(cid)
        if container is None:
            return '', f'Error response from daemon: No such container: {cid}\n', 1
        return container['logs'], '', 0

    return run


def container_rm(args):
    cid = args[-1]

    def run(state):
        if cid not in state['containers']:
            return '', f'Error response from daemon: No such container: {cid}\n', 1
        del state['containers'][cid]
        return cid + '\n', '', 0

    return run


args = sys.argv[1:]
entry = {'args': args, 'run': os.environ.get('FAKE_RUN', '')}
inherited_fd = os.environ.get('FAKE_INHERITED_FD')
if inherited_fd:
    try:
        target = os.readlink('/proc/self/fd/8')
    except OSError:
        print('fake docker: inherited fd 8 is closed', file=sys.stderr)
        sys.exit(98)
    if os.path.realpath(target) != os.path.realpath(inherited_fd):
        print(f'fake docker: inherited fd 8 points at {target}, expected {inherited_fd}', file=sys.stderr)
        sys.exit(98)


def log_only(state):
    state['calls'].append(entry)
    return '', '', 0


if args[:1] == ['build']:
    locked(log_only)
    sys.stdin.buffer.read()
    marker = os.environ.get('FAKE_BUILD_BLOCK')
    if marker:
        pathlib.Path(marker).write_text('blocked')
        release = pathlib.Path(os.environ['FAKE_BUILD_RELEASE'])
        deadline = time.monotonic() + 20
        while not release.exists():
            if time.monotonic() > deadline:
                print('fake docker build timed out', file=sys.stderr)
                sys.exit(1)
            time.sleep(0.02)
    mutate(build_finish(args))
else:
    if args[:2] == ['image', 'ls']:
        handler = image_ls(args)
    elif args[:2] == ['image', 'inspect']:
        handler = image_inspect(args)
    elif args[:2] == ['image', 'tag']:
        handler = image_tag(args)
    elif args[:2] == ['image', 'rm']:
        handler = image_rm(args)
    elif args[:1] == ['run']:
        handler = docker_run(args)
    elif args[:1] == ['wait']:
        handler = container_wait(args)
    elif args[:1] == ['logs']:
        handler = container_logs(args)
    elif args[:2] == ['container', 'rm']:
        handler = container_rm(args)
    else:
        print('fake docker: unexpected command: ' + repr(args), file=sys.stderr)
        sys.exit(99)

    def logged(state):
        state['calls'].append(entry)
        return handler(state)

    mutate(logged)
'''


class GatewayContainerCleanupTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix='viptv-gateway-container-')
        self.root = Path(self.directory.name)
        self.bin = self.root / 'bin'
        self.bin.mkdir()
        self.state_path = self.root / 'docker-state.json'
        self.lock_path = self.root / 'fixture.lock'
        fake = self.bin / 'docker'
        fake.write_text(FAKE_DOCKER.replace('{python}', sys.executable))
        fake.chmod(0o700)
        self.gateway_id = 'sha256:' + hashlib.sha256(b'gateway-image').hexdigest()
        self.base_state = {
            'images': {},
            'tags': {},
            'containers': {},
            'calls': [],
            'seq': 0,
            'clock': 1800000000,
        }
        self.write_state()
        self.seed_image(['viptv/playback-gateway:test'], image_id=self.gateway_id,
                        created='2026-11-01T00:00:00Z')
        self.repo = self.make_repo('repo-a', 'a')

    def tearDown(self):
        self.directory.cleanup()

    def seed_image(self, tags, labels=None, created='2026-11-01T00:00:00Z', image_id=None, parent=None):
        state = self.read_state()
        img = self.seed_into(state, tags, labels, created, image_id, parent)
        self.write_state(state)
        return img

    def seed_into(self, state, tags, labels=None, created='2026-11-01T00:00:00Z', image_id=None, parent=None):
        if image_id is None:
            state['seq'] += 1
            image_id = 'sha256:' + hashlib.sha256(f"seed-{state['seq']}".encode()).hexdigest()
        img = {'id': image_id, 'tags': list(tags), 'labels': dict(labels or {}),
               'created': created, 'parent': parent}
        state['images'][image_id] = img
        for tag in tags:
            state['tags'][tag] = image_id
        return img

    def read_state(self):
        return json.loads(self.state_path.read_text())

    def write_state(self, state=None):
        self.state_path.write_text(json.dumps(state if state is not None else self.base_state))

    def make_repo(self, name, marker):
        repo = self.root / name
        (repo / 'scripts').mkdir(parents=True)
        (repo / 'server').mkdir()
        (repo / 'fixtures').mkdir()
        shutil.copy2(SCRIPT, repo / 'scripts' / 'check-gateway-container.sh')
        shutil.copy2(DOCKERFILE, repo / 'scripts' / 'gateway-fixture.Dockerfile')
        (repo / 'server' / 'marker.txt').write_text(marker)
        (repo / 'fixtures' / 'marker.txt').write_text(marker)
        subprocess.run(['git', 'init', '-q', str(repo)], check=True)
        subprocess.run(['git', '-C', str(repo), 'config', 'user.name', 'fixture'], check=True)
        subprocess.run(['git', '-C', str(repo), 'config', 'user.email', 'fixture@example.invalid'], check=True)
        subprocess.run(['git', '-C', str(repo), 'add', '-A'], check=True)
        subprocess.run(['git', '-C', str(repo), 'commit', '-q', '-m', 'fixture'], check=True)
        return repo

    def environment(self, **updates):
        env = dict(os.environ)
        for key in list(env):
            if key.startswith('FAKE_'):
                env.pop(key)
        env.update({
            'PATH': str(self.bin) + os.pathsep + env.get('PATH', ''),
            'FAKE_DOCKER_STATE': str(self.state_path),
            'VIPTV_FIXTURE_LOCK': str(self.lock_path),
        })
        env.update(updates)
        return env

    def check_command(self, repo=None):
        repo = repo or self.repo
        return [BASH, str(repo / 'scripts' / 'check-gateway-container.sh'), 'viptv/playback-gateway:test']

    def run_check(self, repo=None, timeout=20, **updates):
        return subprocess.run(self.check_command(repo), env=self.environment(**updates),
                              text=True, capture_output=True, timeout=timeout)

    def fixture_tags(self, state):
        return sorted(tag for tag in state['tags'] if tag.startswith('viptv-backend-gateway-fixture:'))

    def parent_tags(self, state):
        return sorted(tag for tag in state['tags'] if tag.startswith('viptv-qualification-parent:'))

    def own_fixture_tag(self, state):
        tags = []
        for call in state['calls']:
            args = call['args']
            if args[:1] == ['build'] and '--tag' in args:
                tags.append(args[args.index('--tag') + 1])
        self.assertEqual(len(tags), 1, tags)
        return tags[0]

    def image_rm_calls(self, state):
        calls = [call['args'] for call in state['calls'] if call['args'][:2] == ['image', 'rm']]
        for args in calls:
            self.assertTrue(all(not arg.startswith('-') for arg in args[2:]), args)
        return calls

    def seed_old_fixtures(self, count=4):
        state = self.read_state()
        images = []
        self.fixture_chains = {}
        for number in range(1, count + 1):
            tag = f'viptv-backend-gateway-fixture:old{number}'
            parent = self.gateway_id
            chain = []
            for _ in range(2):
                intermediate = self.seed_into(
                    state, [],
                    labels={'tech.syek.viptv.fixture.gateway-image': self.gateway_id},
                    created=f'2026-11-0{number}T00:00:00Z', parent=parent)
                chain.append(intermediate['id'])
                parent = intermediate['id']
            self.fixture_chains[tag] = chain
            images.append(self.seed_into(
                state, [tag],
                labels={'tech.syek.viptv.fixture.gateway-image': self.gateway_id},
                created=f'2026-11-0{number}T00:00:00Z', parent=parent))
        self.write_state(state)
        return images

    def test_keeps_two_newest_and_removes_older_plus_unreferenced_parent(self):
        self.seed_old_fixtures()
        state = self.read_state()
        other_id = 'sha256:' + hashlib.sha256(b'other-gateway').hexdigest()
        other_parent = 'viptv-qualification-parent:' + other_id[7:]
        self.seed_into(state, ['viptv/playback-gateway:old', other_parent],
                       image_id=other_id, created='2026-10-01T00:00:00Z')
        current_parent = 'viptv-qualification-parent:' + self.gateway_id[7:]
        state['images'][self.gateway_id]['tags'].append(current_parent)
        state['tags'][current_parent] = self.gateway_id
        self.seed_into(state, ['foreign:latest'], created='2026-10-02T00:00:00Z')
        self.seed_into(state, ['viptv-backend-gateway-fixture-extra:keep'], created='2026-10-03T00:00:00Z')
        self.seed_into(state, ['viptv-qualification-parent-extra:keep'], created='2026-10-04T00:00:00Z')
        foreign_untagged = self.seed_into(state, [], labels={'unrelated': 'yes'}, created='2026-10-05T00:00:00Z')
        self.write_state(state)

        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        state = self.read_state()
        own = self.own_fixture_tag(state)
        self.assertEqual(set(self.fixture_tags(state)),
                         {own, 'viptv-backend-gateway-fixture:old4', 'viptv-backend-gateway-fixture:old3'})
        self.assertIn(current_parent, state['tags'])
        self.assertNotIn(other_parent, state['tags'])
        self.assertIn('viptv/playback-gateway:old', state['tags'])
        self.assertIn('foreign:latest', state['tags'])
        self.assertIn('viptv-backend-gateway-fixture-extra:keep', state['tags'])
        self.assertIn('viptv-qualification-parent-extra:keep', state['tags'])
        self.assertIn(foreign_untagged['id'], state['images'])
        self.assertEqual(state['containers'], {})
        calls = self.image_rm_calls(state)
        self.assertTrue(all(len(args) == 3 for args in calls))
        for args in calls:
            ref = args[2]
            hex_id = len(ref) == 12 and all(ch in '0123456789abcdef' for ch in ref)
            self.assertTrue(ref.startswith((
                'viptv-backend-gateway-fixture:', 'viptv-qualification-parent:', 'sha256:')) or hex_id, ref)
        removed = {args[2] for args in calls
                   if args[2].startswith(('viptv-backend-gateway-fixture:', 'viptv-qualification-parent:'))}
        self.assertEqual(removed, {
            'viptv-backend-gateway-fixture:old1',
            'viptv-backend-gateway-fixture:old2',
            other_parent,
        })
        removed_ids = {args[2] for args in calls if args[2].startswith('sha256:')}
        removed_chains = set(self.fixture_chains['viptv-backend-gateway-fixture:old1']
                             + self.fixture_chains['viptv-backend-gateway-fixture:old2'])
        self.assertEqual(removed_ids, removed_chains)
        self.assertEqual(removed_ids & {
            self.fixture_chains['viptv-backend-gateway-fixture:old3'][0],
            self.fixture_chains['viptv-backend-gateway-fixture:old4'][0],
        }, set())
        self.assertIn(self.fixture_chains['viptv-backend-gateway-fixture:old3'][0], state['images'])
        self.assertIn(self.fixture_chains['viptv-backend-gateway-fixture:old4'][0], state['images'])

    def test_skips_image_in_use_and_keeps_exit_status(self):
        images = self.seed_old_fixtures()
        state = self.read_state()
        state['containers']['in-use-container'] = {
            'image_id': images[0]['id'], 'logs': '', 'status': 0,
        }
        self.write_state(state)

        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        state = self.read_state()
        own = self.own_fixture_tag(state)
        self.assertEqual(set(self.fixture_tags(state)), {
            own,
            'viptv-backend-gateway-fixture:old1',
            'viptv-backend-gateway-fixture:old3',
            'viptv-backend-gateway-fixture:old4',
        })
        self.assertIn('in-use-container', state['containers'])
        self.assertIn('viptv-backend-gateway-fixture:old1',
                      {args[2] for args in self.image_rm_calls(state)})
        for intermediate in self.fixture_chains['viptv-backend-gateway-fixture:old1']:
            self.assertIn(intermediate, state['images'])
        for intermediate in self.fixture_chains['viptv-backend-gateway-fixture:old2']:
            self.assertNotIn(intermediate, state['images'])

    def test_failed_check_cleans_up_and_still_fails(self):
        images = self.seed_old_fixtures()
        state = self.read_state()
        state['containers']['in-use-container'] = {
            'image_id': images[0]['id'], 'logs': '', 'status': 0,
        }
        self.write_state(state)

        result = self.run_check(FAKE_TEST_FAIL='1')
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        state = self.read_state()
        own = self.own_fixture_tag(state)
        self.assertEqual(set(self.fixture_tags(state)), {
            own,
            'viptv-backend-gateway-fixture:old1',
            'viptv-backend-gateway-fixture:old3',
            'viptv-backend-gateway-fixture:old4',
        })
        self.assertEqual({cid for cid in state['containers']}, {'in-use-container'})
        self.assertFalse(any(img['labels'].get('tech.syek.viptv.fixture.stage') == 'build'
                             for img in state['images'].values()))
        for intermediate in self.fixture_chains['viptv-backend-gateway-fixture:old1']:
            self.assertIn(intermediate, state['images'])
        for intermediate in self.fixture_chains['viptv-backend-gateway-fixture:old2']:
            self.assertNotIn(intermediate, state['images'])

    def test_failed_build_removes_stage_images_and_keeps_failure(self):
        self.seed_old_fixtures()
        result = self.run_check(FAKE_BUILD_FAIL='1')
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        state = self.read_state()
        self.assertEqual(set(self.fixture_tags(state)), {
            'viptv-backend-gateway-fixture:old3',
            'viptv-backend-gateway-fixture:old4',
        })
        self.assertFalse(any(img['labels'].get('tech.syek.viptv.fixture.stage') == 'build'
                             for img in state['images'].values()))
        self.assertEqual(state['containers'], {})
        for intermediate in self.fixture_chains['viptv-backend-gateway-fixture:old2']:
            self.assertNotIn(intermediate, state['images'])
        for intermediate in self.fixture_chains['viptv-backend-gateway-fixture:old3']:
            self.assertIn(intermediate, state['images'])

    def test_removes_stale_labelled_stages_children_first_and_keeps_foreign(self):
        state = self.read_state()
        parent = None
        stale_ids = []
        for number in range(1, 4):
            img = self.seed_into(
                state, [], labels={'tech.syek.viptv.fixture.stage': 'build'},
                created=f'2026-10-0{number}T00:00:00Z', parent=parent)
            stale_ids.append(img['id'])
            parent = img['id']
        foreign_untagged = self.seed_into(state, [], labels={'other': 'keep'},
                                          created='2026-10-01T00:00:00Z')
        self.write_state(state)

        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        state = self.read_state()
        self.assertFalse(any(img['labels'].get('tech.syek.viptv.fixture.stage') == 'build'
                             for img in state['images'].values()))
        self.assertIn(foreign_untagged['id'], state['images'])
        removed_ids = [args[2] for args in self.image_rm_calls(state)]
        short_stale = [img_id[7:19] for img_id in stale_ids]
        positions = [removed_ids.index(img_id) for img_id in reversed(short_stale)]
        self.assertEqual(positions, sorted(positions))

    def test_starts_with_an_existing_read_only_lock(self):
        if os.geteuid() == 0:
            self.skipTest('root can write the lock file')
        lock = self.root / 'read-only.lock'
        lock.write_text('')
        lock.chmod(0o444)
        result = self.run_check(VIPTV_FIXTURE_LOCK=str(lock))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_keeps_an_inherited_fd8_lock(self):
        caller_lock = self.root / 'caller-fd8.lock'
        caller_lock.write_text('')
        command = [
            BASH, '-c',
            'exec 8<"$1"; flock -n 8 || exit 90; export FAKE_INHERITED_FD="$1"; shift; exec "$@"',
            'lock-wrapper', str(caller_lock),
            BASH, str(self.repo / 'scripts' / 'check-gateway-container.sh'), 'viptv/playback-gateway:test',
        ]
        result = subprocess.run(command, env=self.environment(), text=True,
                                capture_output=True, timeout=20)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_two_runs_do_not_remove_each_others_image(self):
        other_repo = self.make_repo('repo-b', 'b')
        marker = self.root / 'blocked.marker'
        release = self.root / 'release.marker'
        first = subprocess.Popen(
            self.check_command(), env=self.environment(
                FAKE_RUN='A', FAKE_BUILD_BLOCK=str(marker), FAKE_BUILD_RELEASE=str(release)),
            text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            deadline = 10
            waited = 0
            while not marker.exists() and waited < deadline * 20:
                if first.poll() is not None:
                    break
                time.sleep(0.05)
                waited += 1
            self.assertTrue(marker.exists(), 'first run never reached its build')
            second = subprocess.Popen(
                self.check_command(other_repo), env=self.environment(FAKE_RUN='B'),
                text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            time.sleep(0.4)
            self.assertIsNone(second.poll(), 'second run did not wait for the first')
            state = self.read_state()
            b_mutations = [call for call in state['calls'] if call['run'] == 'B'
                           and (call['args'][:1] == ['build'] or call['args'][:2] == ['image', 'tag'])]
            self.assertEqual(b_mutations, [])
            builds = [call for call in state['calls'] if call['args'][:1] == ['build']]
            self.assertEqual([call['run'] for call in builds], ['A'])
            release.write_text('go')
            first_out, first_err = first.communicate(timeout=20)
            second_out, second_err = second.communicate(timeout=20)
        finally:
            if first.poll() is None:
                first.kill()
                first.wait()
        self.assertEqual(first.returncode, 0, first_out + first_err)
        self.assertEqual(second.returncode, 0, second_out + second_err)
        state = self.read_state()
        build_tags = []
        for call in state['calls']:
            if call['args'][:1] == ['build']:
                build_tags.append(call['args'][call['args'].index('--tag') + 1])
        self.assertEqual(len(build_tags), 2, build_tags)
        for tag in build_tags:
            self.assertIn(tag, state['tags'])
        calls = state['calls']
        first_cleanup = next(i for i, call in enumerate(calls)
                             if call['run'] == 'A' and call['args'][:2] == ['container', 'rm'])
        first_b_mutation = next(i for i, call in enumerate(calls)
                                if call['run'] == 'B'
                                and (call['args'][:1] == ['build'] or call['args'][:2] == ['image', 'tag']))
        self.assertLess(first_cleanup, first_b_mutation)


if __name__ == '__main__':
    unittest.main()
