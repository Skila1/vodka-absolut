import assert from 'node:assert/strict'
import test from 'node:test'
import { dualsenseFields, launchFields } from '../src/controls.ts'

test('DualSense gyro is L2-only and offers independent sensitivity and smoothing', () => {
  const keys = dualsenseFields.filter(key => key.startsWith('dsGyro'))
  assert.deepEqual(keys, ['dsGyro', 'dsGyroX', 'dsGyroY', 'dsGyroInvertY', 'dsGyroSmoothing'])
  const fields = keys.map(key => launchFields.find(field => field.key === key))
  assert.deepEqual(fields.map(field => field.control), ['toggle', 'integer', 'integer', 'toggle', 'select'])
  assert.match(fields[0].label, /Hold L2/)
  for (const axis of fields.slice(1, 3)) {
    assert.deepEqual([axis.min, axis.max, axis.unit], [1, 300, '%'])
  }
  assert.deepEqual(fields[4].choices.map(([value]) => value), ['off', 'low', 'medium', 'high'])
})
