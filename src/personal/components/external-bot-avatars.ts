import type { ExternalBotPlatform } from "../../../shared/external-bots";
import grokBotIcon from "../assets/external-bots/grok-bot.png";
import museJollyIcon from "../assets/external-bots/muse-jolly.png";
import openaiDotIcon from "../assets/external-bots/openai-dot.png";

export const EXTERNAL_BOT_AVATARS: Record<ExternalBotPlatform, string> = {
  grok: grokBotIcon,
  muse: museJollyIcon,
  dot: openaiDotIcon,
};
