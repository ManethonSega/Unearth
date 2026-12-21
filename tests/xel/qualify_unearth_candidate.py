"""Test-only recovery comparison. Never accepts a user path or device.
All test data is generated below or checksum-pinned public NIST DFR-01.
Candidate runs with only exact regular input, read-only executable, bounded
private tmpfs, no network/capabilities and disposable process limits.
"""
import bz2
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

ARCHIVE_SHA = '1f98fc96dfc8fe8ae53f51be391f47fcb08065d9f94aafbaa9d6d479382b0cea'
IMAGE_SHA = '855e7dfdc3a807beae3dadd519243f1c047d9a7bd2c08a4e70e7a8eda8f75901'
EXPECTED_SHA = 'ff736588517912e854040ac0616ffe966f6cb915fc1fce5247579ac3e6f7d2db'
UPSTREAM = '8b307669b1292b6abdbbfadc22e7eed81b67e686'

def sha(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()

def digest(data):
    return hashlib.sha256(data).hexdigest()

def cmd(args):
    return subprocess.run(args, check=True, text=True, capture_output=True, timeout=60).stdout

def run_candidate(image, binary, case, expected, *, extra_args=()):
    if not image.is_file() or image.is_symlink():
        raise ValueError('Expected generated regular image')
    before = sha(image)
    name = 'xel-unearth-' + os.urandom(8).hex()
    stage = '''set -eu
/unearth undelete /input.dd --offset 0 --output /work/out --max-size 16777216 --report /work/report.json "$@" >&2
printf 'CANDIDATE_MANIFEST\\n'
find /work/out -type f -print0 | sort -z | xargs -0 -r sha256sum
printf 'CANDIDATE_REPORT\\n'
cat /work/report.json
'''
    args = ['docker', 'run', '--rm', '--name', name, '--network', 'none', '--read-only',
            '--cap-drop', 'ALL', '--security-opt', 'no-new-privileges', '--pids-limit', '32',
            '--memory', '768m', '--cpus', '1', '--user', '65534:65534',
            '--tmpfs', '/work:rw,nosuid,nodev,noexec,size=64m,nr_inodes=512,mode=1777',
            '--mount', f'type=bind,source={image},target=/input.dd,readonly',
            '--mount', f'type=bind,source={binary},target=/unearth,readonly',
            'ubuntu:24.04', '/bin/bash', '-c', stage, 'qualification', *extra_args]
    started=time.monotonic()
    result={'case':case,'image_sha256':before,'image_bytes':image.stat().st_size,'expected':expected}
    try:
        p=subprocess.run(args, capture_output=True, text=True, timeout=120)
        result.update(returncode=p.returncode, stderr=p.stderr[-12000:])
        if p.returncode==0:
            manifest, sep, report=p.stdout.partition('CANDIDATE_REPORT\n')
            if not sep or not manifest.startswith('CANDIDATE_MANIFEST\n'):
                raise ValueError('Missing candidate result sections')
            found={}
            for line in manifest.splitlines()[1:]:
                match=re.fullmatch(r'([a-f0-9]{64})  /work/out/(.+)',line)
                if not match:
                    raise ValueError('Unsafe or ambiguous diagnostic output name')
                found[match[2]]=match[1]
            result['candidate_hashes']=found
            result['native_report']=json.loads(report)
            result['comparisons']={key:('absent' if key not in found else 'exact' if found[key]==value else 'different') for key,value in expected.items()}
            result['unexpected_paths']=sorted(set(found)-set(expected))
    except subprocess.TimeoutExpired:
        result['error']='timeout'
    finally:
        subprocess.run(['docker','rm','-f',name],capture_output=True,timeout=30)
        result['source_unchanged']=sha(image)==before
        result['seconds']=round(time.monotonic()-started,3)
    return result

def make_synthetic(base):
    # debugfs only on a fresh regular image; no mounting or device access.
    image=base/'clean.dd'
    with image.open('xb') as f: f.truncate(64*1024**2)
    cmd(['mkfs.ext4','-q','-F','-b','4096','-O','64bit,metadata_csum',str(image)])
    blobs={'keep.txt':b'K'*8192,'gone.txt':bytes(range(256))*32,'a':b'A'*4096,'b.txt':b'B'*4096}
    for key,value in blobs.items(): (base/key).write_bytes(value)
    def debugfs(command,write=False):
        return cmd(['debugfs',*(['-w'] if write else []),'-R',command,str(image)])
    for name in ('keep.txt','gone.txt','a','b.txt'):
        debugfs(f'write {base/name} /{name}',True)
    for name,value in blobs.items():
        check=base/('check-'+name)
        debugfs(f'dump /{name} {check}')
        if check.read_bytes()!=value:raise ValueError('Fixture allocation did not match independent payload')
    blocks=[int(x) for x in debugfs('blocks /gone.txt').split()]
    assert len(blocks)==2 and len(set(blocks))==2, blocks
    for name in ('gone.txt','b.txt'): debugfs(f'rm /{name}',True)
    # Explicitly verify the deleted path is no longer allocated.
    for name in ('gone.txt','b.txt'):
        if name in debugfs('ls -l /'): raise ValueError('Fixture deletion failed')
    expected={name:digest(blobs[name]) for name in ('gone.txt','b.txt')}
    altered=base/'overwritten.dd';shutil.copyfile(image,altered)
    with altered.open('r+b') as out:
        for block in blocks:
            out.seek(block*4096);out.write(b'X'*4096)
    return image,altered,expected

def main(binary,archive):
    binary=Path(binary).resolve(strict=True);archive=Path(archive).resolve(strict=True)
    if archive.stat().st_size!=2277386 or sha(archive)!=ARCHIVE_SHA:
        raise ValueError('NIST archive identity mismatch')
    with tempfile.TemporaryDirectory(prefix='xel-unearth-eval-') as tmp:
        base=Path(tmp);base.chmod(0o755)
        image=base/'dfr-01-ext4.dd';h=hashlib.sha256();n=0
        start=1302472*512; length=651236*512
        with bz2.open(archive,'rb') as src,image.open('xb') as dst:
            for chunk in iter(lambda:src.read(4*1024**2),b''):
                h.update(chunk); end=n+len(chunk)
                lo=max(n,start);hi=min(end,start+length)
                if lo<hi: dst.write(chunk[lo-n:hi-n])
                n=end
                if n>1073742336: raise ValueError('Reference exceeds bound')
        if n!=1073742336 or h.hexdigest()!=IMAGE_SHA or image.stat().st_size!=length:
            raise ValueError('NIST reference changed')
        with image.open('rb') as f:
            f.seek((1319378-1302472)*512); assert digest(f.read(712))==EXPECTED_SHA
        clean,altered,truth=make_synthetic(base)
        for p in (image,clean,altered):p.chmod(0o444)
        results=[run_candidate(image,binary,'NIST DFR-01 ext4 partition',{'Botein.txt':EXPECTED_SHA}),
                 run_candidate(clean,binary,'modern ext4 unoverwritten debugfs deletion',truth),
                 run_candidate(altered,binary,'same image with known deleted payload overwritten',truth)]
        for row in results:
            print('UNEARTH_CASE '+json.dumps(row,sort_keys=True),flush=True)
        positive=all(r.get('returncode')==0 and r['source_unchanged'] and not r.get('unexpected_paths') and set(r.get('comparisons',{}))==set(r['expected']) and all(x=='exact' for x in r['comparisons'].values()) for r in results[:2])
        # Unoverwritten b.txt may remain exact, but gone.txt must not be presented
        # as recovered original if its old data blocks have been overwritten.
        negative=results[2].get('returncode')==0 and results[2]['source_unchanged'] and results[2].get('comparisons',{}).get('gone.txt')=='absent' and not results[2].get('unexpected_paths')
        report={'upstream_sha':UPSTREAM,'binary_sha256':sha(binary),'archive_sha256':ARCHIVE_SHA,'positive_gate':positive,'overwrite_negative_gate':negative,'results':results,'adoption_qualified':False}
        print('UNEARTH_SUMMARY '+json.dumps(report,sort_keys=True),flush=True)
        # Even a passing benchmark is not product qualification; integration,
        # journal provenance, confinement and packaging gates are separate.
        if not positive or not negative:raise SystemExit(2)

if __name__=='__main__':
    main(*sys.argv[1:])
