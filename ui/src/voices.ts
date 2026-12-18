export interface VoicePreset {
  name: string;
  trait: string;
  tagline: string;
  colorA: string;
  colorB: string;
  glow: string;
}

export const VOICE_PRESETS: VoicePreset[] = [
  {
    name: "Fola",
    trait: "Default · Natural",
    tagline: "Balanced, clear, and easygoing.",
    colorA: "#164BFF",
    colorB: "#43F0F7",
    glow: "rgba(67, 240, 247, 0.42)",
  },
  {
    name: "Aoede",
    trait: "Breezy",
    tagline: "Light, airy, and conversational.",
    colorA: "#0EA5E9",
    colorB: "#34D399",
    glow: "rgba(52, 211, 153, 0.4)",
  },
  {
    name: "Kore",
    trait: "Firm",
    tagline: "Confident, crisp, and direct.",
    colorA: "#7C3AED",
    colorB: "#C084FC",
    glow: "rgba(192, 132, 252, 0.4)",
  },
  {
    name: "Puck",
    trait: "Upbeat",
    tagline: "Playful, quick, and energetic.",
    colorA: "#F97316",
    colorB: "#FACC15",
    glow: "rgba(250, 204, 21, 0.42)",
  },
  {
    name: "Zephyr",
    trait: "Bright",
    tagline: "Fresh, sparkling, and alert.",
    colorA: "#0284C7",
    colorB: "#67E8F9",
    glow: "rgba(103, 232, 249, 0.4)",
  },
  {
    name: "Charon",
    trait: "Informative",
    tagline: "Steady, composed, and articulate.",
    colorA: "#4338CA",
    colorB: "#818CF8",
    glow: "rgba(129, 140, 248, 0.38)",
  },
  {
    name: "Fenrir",
    trait: "Excitable",
    tagline: "Bold, lively, and expressive.",
    colorA: "#E11D48",
    colorB: "#FB7185",
    glow: "rgba(251, 113, 133, 0.42)",
  },
  {
    name: "Leda",
    trait: "Youthful",
    tagline: "Friendly, agile, and upbeat.",
    colorA: "#DB2777",
    colorB: "#F9A8D4",
    glow: "rgba(249, 168, 212, 0.4)",
  },
  {
    name: "Orus",
    trait: "Firm",
    tagline: "Grounded, focused, and strong.",
    colorA: "#B45309",
    colorB: "#F59E0B",
    glow: "rgba(245, 158, 11, 0.4)",
  },
  {
    name: "Sulafat",
    trait: "Warm",
    tagline: "Welcoming, smooth, and reassuring.",
    colorA: "#EA580C",
    colorB: "#FDE047",
    glow: "rgba(253, 224, 71, 0.38)",
  },
  {
    name: "Achird",
    trait: "Friendly",
    tagline: "Approachable, kind, and natural.",
    colorA: "#059669",
    colorB: "#6EE7B7",
    glow: "rgba(110, 231, 183, 0.38)",
  },
  {
    name: "Vindemiatrix",
    trait: "Gentle",
    tagline: "Soft-spoken, calm, and thoughtful.",
    colorA: "#8B5CF6",
    colorB: "#DDD6FE",
    glow: "rgba(221, 214, 254, 0.36)",
  },
  {
    name: "Schedar",
    trait: "Even",
    tagline: "Measured, neutral, and steady.",
    colorA: "#0D9488",
    colorB: "#5EEAD4",
    glow: "rgba(94, 234, 212, 0.38)",
  },
  {
    name: "Iapetus",
    trait: "Clear",
    tagline: "Sharp, precise, and effortless.",
    colorA: "#2563EB",
    colorB: "#93C5FD",
    glow: "rgba(147, 197, 253, 0.4)",
  },
  {
    name: "Algieba",
    trait: "Smooth",
    tagline: "Velvety, polished, and flowing.",
    colorA: "#A21CAF",
    colorB: "#F472B6",
    glow: "rgba(244, 114, 182, 0.4)",
  },
  {
    name: "Achernar",
    trait: "Soft",
    tagline: "Quiet, airy, and relaxed.",
    colorA: "#4F46E5",
    colorB: "#A5B4FC",
    glow: "rgba(165, 180, 252, 0.36)",
  },
];

export function findVoice(name: string): VoicePreset {
  return VOICE_PRESETS.find((v) => v.name === name) ?? VOICE_PRESETS[0];
}

export function voicePreviewUrl(name: string): string {
  return `./voices/${name.toLowerCase()}.m4a`;
}
