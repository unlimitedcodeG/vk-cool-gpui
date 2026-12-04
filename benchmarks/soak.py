"""One-minute animation memory check, using the same process-tree sampler."""
import json
from run import measure,OUTPUT
result=measure('gpui','gif',99,60,10)
raw=json.loads((OUTPUT/'gpui-gif-99.json').read_text(encoding='utf-8'))['raw']
n=len(raw)//6
first=sum(r['private_bytes'] for r in raw[:n])/n/2**20
last=sum(r['private_bytes'] for r in raw[-n:])/n/2**20
result.update(first_10s_private_mib=first,last_10s_private_mib=last,delta_mib=last-first)
(OUTPUT/'soak.json').write_text(json.dumps(result,indent=2),encoding='utf-8')
print(json.dumps(result),flush=True)
