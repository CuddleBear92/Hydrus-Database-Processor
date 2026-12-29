import assert from 'node:assert/strict';
import {reportFilename} from '../src/report.ts';
const time=Date.parse('2026-12-25T22:04:29.123Z');
assert.equal(reportFilename({mode:'offline-inspection',processor_preview:14,operation_completed_unix_ms:time,members:{'client.db':{hydrus_version:652}}},13), 'hydrus-inspection-preview14-hydrus-v652-2026-12-25T220429-123Z.json');
assert.equal(reportFilename({mode:'targeted-inspection'},0,time),'hydrus-targeted-inspection-development-2026-12-25T220429-123Z.json');
assert.equal(reportFilename({mode:'recovery',files:{'client.db':{metadata:{hydrus_version:651}}}},14,time),'hydrus-recovery-preview14-hydrus-v651-2026-12-25T220429-123Z.json');
assert.notEqual(reportFilename({},14,time),reportFilename({},14,time+1));

assert.equal(reportFilename({mode:'cache-repair'},15,time),'hydrus-cache-repair-preview15-2026-12-25T220429-123Z.json');
