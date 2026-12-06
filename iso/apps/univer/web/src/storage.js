// Keeps one snapshot per editor in localStorage: restored on load, saved every few seconds and on exit.
export function persist(key, getSnapshot) {
  const save = () => {
    try {
      const snapshot = getSnapshot()
      if (snapshot) localStorage.setItem(key, JSON.stringify(snapshot))
    } catch (error) {
      console.warn('no se pudo guardar', error)
    }
  }
  setInterval(save, 5000)
  addEventListener('pagehide', save)
}

export function restore(key) {
  try {
    const raw = localStorage.getItem(key)
    return raw ? JSON.parse(raw) : {}
  } catch {
    return {}
  }
}
