// Each window receives many snapshots per interaction. Count an appearance
// only when entering a new situation, never for a caption or timer update.
export function createVoiceTipTracker() {
  const counts = new Map<string, number>();
  let active = "";
  let visible = false;

  return (kind: string, encounter = kind): boolean => {
    if (active === encounter) return visible;
    active = encounter;
    if (!kind) return (visible = false);

    const key = `gemdive.voiceTips.v1.${kind}`;
    let count = counts.get(kind) ?? 0;
    try {
      const saved = Number(localStorage.getItem(key));
      if (Number.isSafeInteger(saved)) count = Math.max(count, saved);
    } catch {
      // Storage may be disabled. Still limit tips within this window.
    }
    visible = count < 3;
    if (visible) {
      counts.set(kind, count + 1);
      try {
        localStorage.setItem(key, String(count + 1));
      } catch {
        // The in-memory count remains valid.
      }
    }
    return visible;
  };
}
