import { UniverSheetsCorePreset } from '@univerjs/preset-sheets-core'
import SheetsEsES from '@univerjs/preset-sheets-core/locales/es-ES'
import { createUniver, LocaleType, mergeLocales } from '@univerjs/presets'
import '@univerjs/preset-sheets-core/lib/index.css'
import { persist, restore } from './storage.js'

const KEY = 'openclaw-office:sheet'
const { univerAPI } = createUniver({
  locale: LocaleType.ES_ES,
  locales: { [LocaleType.ES_ES]: mergeLocales(SheetsEsES) },
  presets: [UniverSheetsCorePreset({ container: 'app' })],
})

univerAPI.createWorkbook(restore(KEY))
persist(KEY, () => univerAPI.getActiveWorkbook()?.save())
