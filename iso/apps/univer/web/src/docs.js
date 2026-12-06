import { UniverDocsCorePreset } from '@univerjs/preset-docs-core'
import DocsEsES from '@univerjs/preset-docs-core/locales/es-ES'
import { createUniver, LocaleType, mergeLocales } from '@univerjs/presets'
import '@univerjs/preset-docs-core/lib/index.css'
import { persist, restore } from './storage.js'

const KEY = 'openclaw-office:doc'
const { univerAPI } = createUniver({
  locale: LocaleType.ES_ES,
  locales: { [LocaleType.ES_ES]: mergeLocales(DocsEsES) },
  presets: [UniverDocsCorePreset({ container: 'app' })],
})

univerAPI.createDocument(restore(KEY))
persist(KEY, () => univerAPI.getActiveDocument()?.save())
