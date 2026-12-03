import { DatabaseSync } from 'node:sqlite'
import path from 'node:path'

/** Give rows created by this test a known order before reading them through the API. */
export function setFixtureDates(
  field: 'created_at' | 'completed_at' | 'last_activity',
  ids: string[],
) {
  const dataDir = process.env.PECKBOARD_E2E_DATA_DIR
  if (!dataDir) throw new Error('PECKBOARD_E2E_DATA_DIR is not set')
  const db = new DatabaseSync(path.join(dataDir, 'peckboard.db'))
  try {
    db.exec('PRAGMA busy_timeout = 5000')
    const table = field === 'last_activity' ? 'sessions' : 'cards'
    const update = db.prepare(
      `UPDATE ${table} SET ${field} = ? WHERE id = ? AND ${field} IS NOT NULL`,
    )
    ids.forEach((id, index) => {
      const date = new Date(Date.UTC(2020, 0, 1, 0, 0, index)).toISOString()
      if (update.run(date, id).changes !== 1)
        throw new Error(`Missing ${table}.${field} on fixture row ${id}`)
    })
  } finally {
    db.close()
  }
}
