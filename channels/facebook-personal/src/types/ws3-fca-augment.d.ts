// Bridge-owned facade types for ws3-fca 3.5.2.
//
// Why this file exists: the type declarations bundled with ws3-fca
// diverge from its own runtime — they omit or misname exactly the
// methods this bridge calls (the runtime has `listenMqtt`, the types
// say `listen`; the runtime has `unsendMessage`, the types say
// `unsent`; `sendMessage`, `gcmember`, `friend` and
// `setMessageReaction` are missing entirely) and the API interface
// ends in an index signature that erases what safety remains.
//
// So the bridge defines the surface IT uses, with signatures checked
// against the 3.5.2 runtime sources (survey 2026-10-26): the core
// messaging APIs are Promise-only — they accept NO callback, and
// passing one corrupts their argument lists. `src/lib.ts` casts the
// library to this facade exactly once; nothing else in the bridge
// sees the library's own types.

import type { ReadStream } from "fs";

export interface FbAttachment {
  type?: string;
  url?: string;
  largePreviewUrl?: string;
  [key: string]: unknown;
}

export interface FbUserInfo {
  name?: string;
  profileUrl?: string;
  /** Runtime field name in 3.5.2 (the classic-FCA name was thumbSrc). */
  profilePicUrl?: string;
  thumbSrc?: string;
  gender?: string;
  isFriend?: boolean;
  type?: string;
  [key: string]: unknown;
}

export interface FbThread {
  threadID: string;
  name?: string;
  isGroup?: boolean;
  participantIDs?: string[];
  unreadCount?: number;
  messageCount?: number;
  snippet?: string;
  timestamp?: string | number;
  nicknames?: Record<string, string>;
  /**
   * NOT one shape in 3.5.2: getThreadList maps thread_admins to id
   * strings, getThreadInfo passes the raw GraphQL entries (objects
   * with an `id`) through. Tools normalise both to string[].
   */
  adminIDs?: Array<string | { id?: string | number }>;
  emoji?: string;
  color?: string;
  approvalMode?: boolean | number;
  [key: string]: unknown;
}

/** The original message a reply quotes (history + listen shapes). */
export interface FbQuotedMessage {
  messageID?: string;
  senderID?: string;
  body?: string;
  [key: string]: unknown;
}

export interface FbThreadMessage {
  type?: string;
  messageID?: string;
  senderID?: string;
  /** Event rows carry the author under this field instead. */
  author?: string;
  body?: string;
  timestamp?: string | number;
  attachments?: FbAttachment[];
  /** Map of user id -> tagged text, when the message @-mentions. */
  mentions?: Record<string, string>;
  messageReactions?: Array<{ reaction?: string; userID?: string }>;
  messageReply?: FbQuotedMessage | null;
  /** Event rows (type "event"): what kind of thread event this was. */
  logMessageType?: string;
  logMessageBody?: string;
  /** The GraphQL history formatter puts the event text here. */
  snippet?: string;
  [key: string]: unknown;
}

export interface FbOutgoingMessage {
  body?: string;
  attachment?: ReadStream | ReadStream[];
  mentions?: Array<{ tag: string; id: string }>;
  /**
   * Sticker id. The runtime prop is `sticker` on BOTH send paths:
   * sendMessage maps it to the form field `sticker_id`, and
   * sendMessageMqtt maps it to the payload field `sticker_id`.
   */
  sticker?: string;
  /** Link share: sendMessage resolves it into a share attachment. */
  url?: string;
  /** A lone "hot emoji": replaces the body when set (runtime rule). */
  emoji?: string;
  emojiSize?: "small" | "medium" | "large";
  location?: { latitude: number; longitude: number; current?: boolean };
  [key: string]: unknown;
}

export interface FbSendResult {
  threadID?: string;
  messageID?: string;
  timestamp?: string | number;
  [key: string]: unknown;
}

export interface FbFriend {
  userID: string;
  name?: string;
  profilePicture?: string;
  socialContext?: string;
  url?: string;
  [key: string]: unknown;
}

/** One entry of api.theme("list", threadID) in 3.5.2. */
export interface FbTheme {
  id: string;
  name?: string;
  description?: string;
  [key: string]: unknown;
}

/** One entry of api.stickers.search(query) in 3.5.2. */
export interface FbSticker {
  ID?: string;
  stickerID?: string;
  url?: string;
  animatedUrl?: string;
  packID?: string;
  label?: string;
  type?: string;
  [key: string]: unknown;
}

/** gcrule reports failures as a result value, exactly like gcmember. */
export interface FbGcRuleResult {
  type?: string;
  error?: string;
  [key: string]: unknown;
}

export interface FbListenEvent {
  type?: string;
  threadID?: string;
  senderID?: string;
  body?: string;
  messageID?: string;
  timestamp?: string | number;
  attachments?: FbAttachment[];
  mentions?: Record<string, string>;
  messageReply?: FbQuotedMessage | null;
  participantIDs?: string[];
  // message_reaction events
  reaction?: string;
  userID?: string;
  // message_unsend events
  deletionTimestamp?: string | number;
  // event (thread log) events
  logMessageType?: string;
  logMessageBody?: string;
  logMessageData?: unknown;
  author?: string | number;
  // read_receipt events
  reader?: string;
  time?: string | number;
  // typ events
  isTyping?: boolean;
  from?: string | number;
  [key: string]: unknown;
}

/** The object api.listenMqtt returns in 3.5.2: an emitter with stop(). */
export interface FbListenEmitter {
  stop(): void;
}

/** gcmember reports validation failures as a result, not an error. */
export interface FbGcMemberResult {
  type?: string;
  error?: string;
  [key: string]: unknown;
}

export interface FbLoginOptions {
  logLevel?: string;
  selfListen?: boolean;
  listenEvents?: boolean;
  updatePresence?: boolean;
  forceLogin?: boolean;
  userAgent?: string;
  proxy?: string;
  /** Library default TRUE — the bridge always sets this explicitly. */
  autoMarkRead?: boolean;
  /** Library default TRUE — the bridge always sets this explicitly. */
  autoMarkDelivery?: boolean;
  [key: string]: unknown;
}

export type FbLoginCallback = (err: unknown, api: FbApi) => void;

export type FbLoginFn = (
  credentials: { appState: unknown },
  options: FbLoginOptions,
  callback: FbLoginCallback
) => void;

/** The slice of the library's login ctx the bridge reads (api.ctx). */
export interface FbCtx {
  userID?: string;
  /** Set by listenMqtt once it connects; mqtt.js client object. */
  mqttClient?: { connected?: boolean } | null;
  [key: string]: unknown;
}

export interface FbApi {
  /** Present on normal builds; lib.ts tolerates its absence. */
  getCurrentUserID?: () => string;
  userID?: string;
  /** Present on normal builds; lib.ts tolerates its absence. */
  getAppState?: () => unknown[];
  setOptions(options: FbLoginOptions): void;
  /** loginHelper assigns the session ctx onto the api object. */
  ctx?: FbCtx;

  listenMqtt(
    callback: (err: unknown, event?: FbListenEvent) => void
  ): FbListenEmitter;

  /** Promise-only in 3.5.2. Single id in, { id: info } map out. */
  getUserInfo(id: string): Promise<Record<string, FbUserInfo>>;
  /** Promise-only. Tags select the folder; the inbox tag is "INBOX". */
  getThreadList(
    limit: number,
    timestamp: number | null,
    tags: string[]
  ): Promise<FbThread[]>;
  /**
   * Native batch in 3.5.2: a single id resolves to one thread
   * object (or null), an id array resolves to a { id: thread } map.
   */
  getThreadInfo(threadID: string): Promise<FbThread | null>;
  getThreadInfo(threadIDs: string[]): Promise<Record<string, FbThread>>;
  getThreadHistory(
    threadID: string,
    amount: number,
    timestamp: number | null
  ): Promise<FbThreadMessage[]>;

  /**
   * Promise-only: sendMessage(msg, threadID, replyToMessage?,
   * isSingleUser?). There is NO callback parameter — the pre-TS
   * bridge passed one into the replyToMessage slot and every send
   * with it threw inside the library.
   */
  sendMessage(
    msg: string | FbOutgoingMessage,
    threadID: string,
    replyToMessage?: string,
    isSingleUser?: boolean
  ): Promise<FbSendResult>;

  /** Promise-only, exactly two parameters in 3.5.2. */
  setMessageReaction(reaction: string, messageID: string): Promise<unknown>;
  /** Promise-only in 3.5.2 (the bundled types call this `unsent`). */
  unsendMessage(messageID: string): Promise<unknown>;
  /** Fallback for fb_unsend on builds without unsendMessage. */
  deleteMessage?: (messageID: string) => Promise<unknown>;

  /** Callback-or-Promise in 3.5.2; the bridge always awaits it. */
  gcmember(
    action: "add" | "remove",
    userIDs: string | string[],
    threadID: string
  ): Promise<FbGcMemberResult>;
  gcname(title: string, threadID: string): Promise<unknown>;
  nickname(nickname: string, threadID: string, userID: string): Promise<unknown>;

  friend: {
    list(userID?: string): Promise<FbFriend[]>;
    /** Incoming friend requests, formatted like list() entries. */
    requests(): Promise<FbFriend[]>;
  };

  /**
   * pinMessage(action, threadID, messageID?) in 3.5.2. "pin"/"unpin"
   * publish MQTT tasks; "list" resolves to the thread's raw
   * lightspeed payload (the build has no parsed pinned-list API).
   */
  pinMessage(
    action: "pin" | "unpin" | "list",
    threadID: string,
    messageID?: string
  ): Promise<unknown>;
  /**
   * theme(themeName, threadID): the name "list" resolves to the
   * FbTheme array; any other name (matched case-insensitively, by
   * exact name then substring) sets that theme and resolves to an
   * event object.
   */
  theme(themeName: string, threadID: string): Promise<unknown>;
  /** emoji(emoji, threadID): set the thread's quick-reaction emoji. */
  emoji(emoji: string, threadID: string): Promise<unknown>;
  /**
   * gcrule("admin"|"unadmin", userID, threadID): promote/demote a
   * group admin. Failures resolve as {type:"error_gc_rule", error}
   * result values, NOT rejections — callers must translate them.
   */
  gcrule(
    action: "admin" | "unadmin",
    userID: string,
    threadID: string
  ): Promise<FbGcRuleResult>;
  sendTypingIndicator(sendTyping: boolean, threadID: string): Promise<void>;
  /**
   * markAsRead RESOLVES with the error object on failure in 3.5.2
   * (it only rejects on unexpected throws) — callers must check the
   * resolved value for an `error` property.
   */
  markAsRead(threadID: string, read?: boolean): Promise<unknown>;
  /**
   * markAsSeen(seenTimestamp?): marks EVERYTHING seen up to the
   * timestamp — account-wide in 3.5.2, there is no per-thread seen.
   */
  markAsSeen(seenTimestamp?: number): Promise<unknown>;
  stickers: {
    search(query: string): Promise<FbSticker[]>;
  };
  /**
   * editMessage(text, messageID) is SYNCHRONOUS fire-and-forget in
   * 3.5.2: it publishes the MQTT task and returns undefined, with no
   * delivery confirmation of any kind. Throws synchronously when
   * MQTT is not connected.
   */
  editMessage(text: string, messageID: string): void;
  /**
   * shareContact(text, senderID, threadID) is likewise synchronous
   * fire-and-forget MQTT publish in 3.5.2. Note the argument order:
   * the TEXT comes first.
   */
  shareContact(text: string, senderID: string, threadID: string): void;
  /** resolvePhotoUrl(photoID) resolves to the direct photo URL. */
  resolvePhotoUrl(photoID: string): Promise<string>;
  /** logout(): ends the session server-side (POSTs the logout form). */
  logout(): Promise<void>;

  // Deliberately absent: createNewGroup. ws3-fca 3.5.2 has NO
  // group-creation API at all; fb_create_group keeps its honest
  // runtime guard instead of pretending otherwise.
}
