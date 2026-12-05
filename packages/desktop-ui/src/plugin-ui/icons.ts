import {
  Bell,
  Bookmark,
  Calendar,
  Clock,
  FileText,
  Image,
  Inbox,
  Languages,
  Link,
  List,
  MessageCircle,
  NotebookPen,
  Phone,
  Puzzle,
  Search,
  Sparkles,
  Star,
  Tag,
  User,
  Users,
  type LucideIcon,
} from "lucide-react";
import type { IconName } from "@peppy/generated/plugins";

/** The only icons a plugin can name. Anything else draws the default puzzle piece. */
const PLUGIN_ICONS: Record<IconName, LucideIcon> = {
  puzzle: Puzzle,
  inbox: Inbox,
  "message-circle": MessageCircle,
  "file-text": FileText,
  languages: Languages,
  sparkles: Sparkles,
  bookmark: Bookmark,
  star: Star,
  tag: Tag,
  calendar: Calendar,
  clock: Clock,
  search: Search,
  list: List,
  bell: Bell,
  user: User,
  users: Users,
  phone: Phone,
  link: Link,
  image: Image,
  "notebook-pen": NotebookPen,
};

export function pluginIcon(name: string | undefined): LucideIcon {
  return name !== undefined && Object.hasOwn(PLUGIN_ICONS, name) ? PLUGIN_ICONS[name as IconName] : Puzzle;
}

/** Plugin icons from the package arrive as data URLs; anything else is not drawn. */
export function isPluginIconSrc(value: unknown): value is string {
  return typeof value === "string" && /^data:image\/(?:png|jpeg|webp);base64,/.test(value);
}
