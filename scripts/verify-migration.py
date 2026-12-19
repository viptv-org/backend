from pathlib import Path
import hashlib,json
root=Path(__file__).resolve().parents[1]
m=json.loads((root/'MIGRATION.json').read_text())
# Destinations whose re-pin reason is carried by the packaging_changes record.
packaged=set(m.get('packaging_changes',[]))
repinned=0
removed=0
failures=[]
for entry in m['files']:
    p=root/entry['destination']
    if entry.get('removed'):
        # A recorded removal is only valid while the bytes stay gone.
        if p.exists():
            failures.append(f'Recorded removal no longer holds: {p}')
        if entry.get('extracted_sha256') is not None:
            failures.append(f'Removed entry must not carry a content hash: {p}')
        if not (entry.get('reason') or entry['destination'] in packaged):
            failures.append(f'Removed entry needs a reason: {p}')
        removed+=1
        continue
    if not p.exists():
        failures.append(f'Recorded destination is missing: {p}')
        continue
    actual=hashlib.sha256(p.read_bytes()).hexdigest()
    expected=entry.get('extracted_sha256',entry['sha256'])
    if actual!=expected:
        failures.append(f'Migration mismatch: {p} expected {expected} actual {actual}')
        continue
    if actual!=entry['sha256']:
        if not (entry.get('reason') or entry['destination'] in packaged):
            failures.append(f'Re-pinned entry needs a reason: {p}')
        repinned+=1
summary=m.get('divergence_summary',{})
if summary.get('entries')!=len(m['files']):
    failures.append(f"divergence_summary.entries is {summary.get('entries')}, expected {len(m['files'])}")
if summary.get('current_repinned')!=repinned:
    failures.append(f"divergence_summary.current_repinned is {summary.get('current_repinned')}, expected {repinned}")
if summary.get('current_removed')!=removed:
    failures.append(f"divergence_summary.current_removed is {summary.get('current_removed')}, expected {removed}")
if failures:
    raise SystemExit('\n'.join(failures))
print('Migration checksums verified:',len(m['files']),'files')
print('Re-pinned against the extraction revision:',repinned,'entries')
print('Recorded removals confirmed absent:',removed,'entries')
