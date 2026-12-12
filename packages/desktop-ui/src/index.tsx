export { ActionMenu } from "./ActionMenu";
export type { ActionMenuAnchor, ActionMenuDismissal, ActionMenuEntry, ActionMenuItem, ActionMenuProps } from "./ActionMenu";
export { ComposerAttachmentTray, type Attachment, type AttachmentLayout } from "./ComposerAttachmentTray";
export {
  MAX_COMPOSER_ATTACHMENTS,
  MAX_COMPOSER_ATTACHMENT_BYTES,
  MAX_COMPOSER_ATTACHMENT_SIZE_LABEL,
  extractComposerPaste,
  type ComposerPaste,
  type ComposerPasteRejection,
} from "./composerPaste";
export type { DraftAttachmentState } from "./bridge-contracts";
export { BusyIndicator } from "./BusyIndicator";
export { ReplyChip, type ReplyChipProps } from "./ReplyChip";
export { formatComposerReason, InlineStatus, type InlineStatusAction, type InlineStatusItem, type InlineStatusLabels, type InlineStatusTone } from "./InlineStatus";
export { TonePicker, TONE_PRESETS, type TonePickerProps } from "./TonePicker";
export { ToneOverridesProvider, incomingToneSeed, toneIndex, toneStyle, useToneOverrides, useToneStyle, type ToneOverrides } from "./tone";
export { OmniSearch, type OmniNotificationHit, type OmniNotificationResults, type OmniSearchProps, type OmniSearchScope, type OmniTextSegment } from "./OmniSearch";
export { ResizeHandle, type ResizeHandleProps } from "./ResizeHandle";
export { SyncProgress, SHOW_DELAY_MS, snapshotCounts, updateCounts, type SyncProgressProps } from "./SyncProgress";
export { canonicalCount } from "./canonicalCount";
export { errorCode, errorMessage } from "./errorCode";
export { UPDATE_ANNOUNCEMENT, UPDATE_COMPLETE_ANNOUNCEMENT, UPDATE_COMPLETE_TITLE, UPDATE_COMPOSER_DETAIL, UPDATE_COMPOSER_MESSAGE, UPDATE_CONTACTS_NOTE, UPDATE_DETAIL, UPDATE_ERROR, UPDATE_LABEL, UPDATE_NOTIFICATION_NOTE, UPDATE_PAUSED_DESCRIPTION, UPDATE_REPLY_REASON, UPDATE_SEND_FAILURE, UPDATE_SEND_REASON, UPDATE_STATUS_TERM, UPDATE_TITLE } from "./updatePausedCopy";
export { AttachmentStorageSettings, attachmentStorageRemovalText, type AttachmentStorageCopy, type AttachmentStorageSettingsProps, type StoragePurchaseProps, type StoragePurchaseState } from "./AttachmentStorageSettings";
export { BillingElsewhereNotice, type BillingElsewhereCopy, type BillingElsewhereNoticeProps, type BillingElsewhereVariant } from "./BillingElsewhereNotice";
export { StorePlanOptions, type StorePlanOptionsCopy, type StorePlanOptionsProps, type StorePlanState } from "./StorePlanOptions";
export { AgentBrandIcon, type AgentBrandIconProps, type AgentBrandId } from "./AgentBrandIcon";
export { Modal, type ModalProps } from "./Modal";
export { installOverlayScrollbars, OVERLAY_SCROLL_HIDE_DELAY } from "./overlayScroll";
export {
  canonicalRecipientAddress,
  formatPhoneInput,
  formatPhoneNumber,
  isValidPhoneNumber,
  normalizePhoneNumber,
} from "./phone";
import "./styles.css";
import "./avatar-palette.generated.css";
export { CircleCheck, Eye, EyeOff, Pencil, RefreshCw, Send, SmilePlus, Timer, Undo2 } from "lucide-react";
export { NetworkGlyph } from "./network-icons";
// ux.md §0 plugin and connector icons.
export { Database, Globe, List, MessageSquareText, Puzzle, Settings } from "lucide-react";
export { ContactAvatar } from "./ContactAvatar";
export {
  AVATAR_PALETTE_SIZE,
  contactSeed,
  conversationAvatar,
  initials,
  paletteIndex,
  seedKey,
  type AvatarIdentity,
  type AvatarKind,
} from "./avatar";
export {
  formatDateTime,
  formatElapsedShort,
  formatRelativeTime,
  isoDateTime,
  toDate,
  type DateTimeFormatOptions,
  type DateTimeInput,
} from "./datetime";
export {
  Archive,
  ArchiveRestore,
  Bell,
  BellOff,
  Check,
  CheckCheck,
  CheckCircle,
  CircleAlert,
  CircleHelp,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Clock,
  Copy,
  Download,
  ExternalLink,
  FileText,
  Ellipsis,
  CircleX,
  FlaskConical,
  History,
  Image,
  Info,
  ImageDown,
  ImageOff,
  Layers,
  Link,
  ListFilter,
  Loader2,
  Lock,
  LockKeyhole,
  LockOpen,
  Palette,
  MessageSquare,
  MessageSquarePlus,
  Minus,
  Plus,
  Radio,
  PhoneOff,
  Reply,
  RotateCw,
  Search,
  ShieldAlert,
  ShieldCheck,
  Smartphone,
  SquarePen,
  Trash2,
  TriangleAlert,
  User,
  UserMinus,
  UserPlus,
  Users,
  WifiOff,
  X,
} from "lucide-react";

export { AppTitlebar, detectPlatform } from "./AppTitlebar";
export { COMPOSER_TEXTAREA_ID, Composer, mapSelectionThroughEdit } from "./Composer";
export { ConnectionDot } from "./ConnectionDot";
export { ConversationList, isPopoutMode, type Conversation, type ConversationListProps, type ConversationRenameDraft, type ConversationRenameLabels, type ConversationRenameMode, type ConversationRenameStatus, type PopoutMode } from "./ConversationList";
export { NavButtons, isNavigationPosition, type NavigationExtraItem, type NavigationItem, type NavigationOverflowTarget, type NavigationPosition, type NavigationTarget, type NavigationView } from "./NavButtons";
export { Panel } from "./Panel";
export { RecipientChipInput, type RecipientChip, type RecipientChipInputProps, type RecipientSuggestion } from "./RecipientChipInput";
export { RecipientPanel, isRecipientPosition, type RecipientPosition } from "./RecipientPanel";
export { StatusPopover, type PanelStatus, type StatusTone } from "./StatusPopover";
