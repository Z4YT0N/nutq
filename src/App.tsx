import { getCurrentWindow } from '@tauri-apps/api/window'
import { PillContainer } from './pill/PillContainer'
import { Help } from './settings/Help'
import { Settings } from './settings/Settings'

/**
 * One bundle serves every window; the Tauri window label picks the surface. Keeps the pill's
 * first paint cheap, which matters because it has to appear the instant a field is focused.
 */
export default function App() {
  const label = getCurrentWindow().label

  switch (label) {
    case 'pill':
      return <PillContainer />
    case 'settings':
      return <Settings />
    case 'help':
      return <Help />
    default:
      return <Help />
  }
}
