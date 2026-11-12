// Local type shim for zca-js (2.x) — the ONLY place `any` is allowed
// to leak in from the library boundary.
//
// Why this file exists: zca-js ships its own .d.ts files, but its
// package "exports" map points "types" at an index that re-exports a
// directory (`export * from "./dist"`), which moduleResolution
// "NodeNext" cannot follow — every named import (Zalo, Reactions, …)
// fails with TS2305 even though the runtime package works fine. This
// ambient declaration replaces the broken upstream types for the API
// surface the bridge actually uses. Enum values and signatures are
// copied from the installed package's own dist/*.d.ts files.
//
// Deliberately NOT fully typed: the ~150 action methods on the API
// object. actions.ts reaches them through a candidate-name `call()`
// helper (first method that exists wins, otherwise an honest 501),
// so the API interface carries a string index signature typed `any`
// for everything beyond the directly-called methods below. That
// keeps the untyped surface at exactly one boundary instead of
// pretending the whole generated API is hand-verified.

declare module "zca-js" {
  /** zca-js ThreadType: 0 = direct user thread, 1 = group thread. */
  export enum ThreadType {
    User = 0,
    Group = 1,
  }

  /** Reaction icons, keyed by name (values are Zalo's rIcon codes). */
  export enum Reactions {
    HEART = "/-heart",
    LIKE = "/-strong",
    HAHA = ":>",
    WOW = ":o",
    CRY = ":-((",
    ANGRY = ":-h",
    KISS = ":-*",
    TEARS_OF_JOY = ":')",
    SHIT = "/-shit",
    ROSE = "/-rose",
    BROKEN_HEART = "/-break",
    DISLIKE = "/-weak",
    LOVE = ";xx",
    CONFUSED = ";-/",
    WINK = ";-)",
    FADE = "/-fade",
    SUN = "/-li",
    BIRTHDAY = "/-bd",
    BOMB = "/-bome",
    OK = "/-ok",
    PEACE = "/-v",
    THANKS = "/-thanks",
    PUNCH = "/-punch",
    SHARE = "/-share",
    PRAY = "_()_",
    NO = "/-no",
    BAD = "/-bad",
    LOVE_YOU = "/-loveu",
    SAD = "--b",
    VERY_SAD = ":((",
    COOL = "x-)",
    NERD = "8-)",
    BIG_SMILE = ";-d",
    SUNGLASSES = "b-)",
    NEUTRAL = ":--|",
    SAD_FACE = "p-(",
    BYE = ":-bye",
    SLEEPY = "|-)",
    WIPE = ":wipe",
    DIG = ":-dig",
    ANGUISH = "&-(",
    HANDCLAP = ":handclap",
    ANGRY_FACE = ">-|",
    F_CHAIR = ":-f",
    L_CHAIR = ":-l",
    R_CHAIR = ":-r",
    SILENT = ";-x",
    SURPRISE = ":-o",
    EMBARRASSED = ";-s",
    AFRAID = ";-a",
    SAD2 = ":-<",
    BIG_LAUGH = ":))",
    RICH = "$-)",
    BEER = "/-beer",
    NONE = "",
  }

  /** zca-js MuteAction (apis/setMute). */
  export enum MuteAction {
    MUTE = 1,
    UNMUTE = 3,
  }

  /** WebSocket close codes the listener reports (apis/listen CloseReason). */
  export enum CloseReason {
    ManualClosure = 1000,
    AbnormalClosure = 1006,
    DuplicateConnection = 3000,
    KickConnection = 3003,
  }

  /** Error thrown by zca-js API calls; `code` is Zalo's own error code. */
  export class ZaloApiError extends Error {
    code: number | null;
    constructor(message: string, code?: number);
  }

  export type ImageMetadataGetterResponse = {
    width: number;
    height: number;
    size: number;
  } | null;

  export type ImageMetadataGetter = (
    filePath: string,
  ) => Promise<ImageMetadataGetterResponse>;

  /** Constructor options for `new Zalo(...)` (context Options). */
  export interface ZaloOptions {
    selfListen?: boolean;
    checkUpdate?: boolean;
    logging?: boolean;
    apiType?: number;
    apiVersion?: number;
    imageMetadataGetter?: ImageMetadataGetter;
  }

  /**
   * Credentials accepted by `Zalo.login`. `cookie` is a tough-cookie
   * serialized jar at runtime; the bridge stores/loads it as opaque
   * JSON under $BOOM_HOME (mode 0600), so it stays `unknown` here
   * rather than pulling tough-cookie's types into the bridge.
   */
  export interface ZaloCredentials {
    imei: string;
    cookie: unknown;
    userAgent: string;
    language?: string;
  }

  export enum LoginQRCallbackEventType {
    QRCodeGenerated = 0,
    QRCodeExpired = 1,
    QRCodeScanned = 2,
    QRCodeDeclined = 3,
    GotLoginInfo = 4,
  }

  /**
   * Event passed to the loginQR callback. The bridge reads it
   * defensively (all fields optional, coerced with String()), which
   * matches the union of the upstream per-event data shapes:
   * QRCodeGenerated {code, image}, QRCodeScanned {avatar,
   * display_name}, QRCodeDeclined {code}, GotLoginInfo {cookie,
   * imei, userAgent}, QRCodeExpired (data null).
   */
  export interface LoginQRCallbackEvent {
    type: LoginQRCallbackEventType;
    data: {
      code?: string;
      image?: string;
      avatar?: string;
      display_name?: string;
      cookie?: unknown;
      imei?: string;
      userAgent?: string;
      [key: string]: unknown;
    } | null;
    actions: unknown;
  }

  export type LoginQRCallback = (event: LoginQRCallbackEvent) => unknown;

  /** Account profile as returned by fetchAccountInfo().profile. */
  export interface ZaloUser {
    userId: string;
    username: string;
    displayName: string;
    zaloName: string;
    avatar: string;
    [key: string]: unknown;
  }

  export interface FetchAccountInfoResponse {
    profile: ZaloUser;
  }

  /** Inbound message data (models/Message TMessage), fields the bridge reads. */
  export interface ZaloMessageData {
    msgId?: string | number;
    cliMsgId?: string | number;
    uidFrom?: string;
    idTo?: string;
    dName?: string;
    msgType?: string;
    /** Text for text messages; attachment content is an object
     *  (TAttachmentContent: title/description/href/thumb/type/…). */
    content?: unknown;
    ts?: string | number;
    /** Quoted message (TQuote) when this message replies to another. */
    quote?: {
      ownerId?: string;
      cliMsgId?: number;
      globalMsgId?: number;
      msg?: string;
      ts?: number;
      [key: string]: unknown;
    };
    /** Group messages only (TMention[]). */
    mentions?: Array<{ uid: string; pos: number; len: number; type?: number }>;
    [key: string]: unknown;
  }

  export interface ZaloMessage {
    type: ThreadType;
    threadId: string;
    isSelf: boolean;
    data: ZaloMessageData;
  }

  export interface ZaloGroupEvent {
    type: number;
    threadId: string;
    data: {
      groupId?: string;
      updateMembers?: Array<Record<string, unknown>>;
      members?: Array<Record<string, unknown>>;
      newMembers?: Array<Record<string, unknown>>;
      [key: string]: unknown;
    };
  }

  export interface ZaloFriendEvent {
    type: number;
    threadId?: string;
    data: Record<string, unknown>;
  }

  export interface ZaloReaction {
    threadId: string;
    data: {
      threadId?: string;
      [key: string]: unknown;
    };
  }

  /** Typing indicator event (models/Typing: UserTyping | GroupTyping). */
  export interface ZaloTyping {
    type: ThreadType;
    threadId: string;
    isSelf: boolean;
    data: { uid?: string; ts?: string; isPC?: number; gid?: string; [key: string]: unknown };
  }

  /** Seen-receipt event item (models/SeenMessage). */
  export interface ZaloSeenMessage {
    type: ThreadType;
    threadId: string;
    isSelf: boolean;
    data: Record<string, unknown>;
  }

  /** Delivery-receipt event item (models/DeliveredMessage). */
  export interface ZaloDeliveredMessage {
    type: ThreadType;
    threadId: string;
    isSelf: boolean;
    data: Record<string, unknown>;
  }

  /** Message-recall event (models/Undo). */
  export interface ZaloUndo {
    threadId: string;
    isSelf: boolean;
    isGroup: boolean;
    data: Record<string, unknown>;
  }

  /** api.listener — event names/signatures mirror apis/listen.d.ts. */
  export interface ZaloListener {
    on(event: "message", listener: (message: ZaloMessage) => void): unknown;
    on(event: "old_messages", listener: (messages: ZaloMessage[], type: ThreadType) => void): unknown;
    on(event: "group_event", listener: (event: ZaloGroupEvent) => void): unknown;
    on(event: "friend_event", listener: (event: ZaloFriendEvent) => void): unknown;
    on(event: "reaction", listener: (reaction: ZaloReaction) => void): unknown;
    on(event: "typing", listener: (typing: ZaloTyping) => void): unknown;
    on(event: "seen_messages", listener: (messages: ZaloSeenMessage[]) => void): unknown;
    on(event: "delivered_messages", listener: (messages: ZaloDeliveredMessage[]) => void): unknown;
    on(event: "undo", listener: (undo: ZaloUndo) => void): unknown;
    on(event: "connected", listener: () => void): unknown;
    on(
      event: "disconnected" | "closed",
      listener: (code: CloseReason, reason: string) => void,
    ): unknown;
    on(event: "error", listener: (error: unknown) => void): unknown;
    start(options?: { retryOnClose?: boolean }): void;
    stop(): void;
    /** Ask the server to replay older messages (answers arrive as
     *  `old_messages` events). */
    requestOldMessages(threadType: ThreadType, lastMsgId?: string | null): void;
  }

  /** One styled span in a sendMessage payload (st: b|i|u|s|c_<hex>|…). */
  export interface ZaloStyle {
    start: number;
    len: number;
    st: string;
  }

  /** One mention in a sendMessage payload. */
  export interface ZaloMention {
    pos: number;
    len: number;
    uid: string;
  }

  export interface MessageContent {
    msg: string;
    styles?: ZaloStyle[];
    mentions?: ZaloMention[];
    quote?: unknown;
    attachments?: unknown;
    [key: string]: unknown;
  }

  export interface SendMessageResponse {
    message: { msgId: number } | null;
    attachment: Array<{ msgId: number }>;
  }

  /**
   * The logged-in API object. The three members the bridge calls
   * directly are typed; every other method is reached via the
   * candidate-name `call()` helper and intentionally falls through
   * to the `any` index signature (see the header comment).
   */
  export interface API {
    listener: ZaloListener;
    fetchAccountInfo(): Promise<FetchAccountInfoResponse>;
    sendMessage(
      message: MessageContent | string,
      threadId: string,
      type?: ThreadType,
    ): Promise<SendMessageResponse>;
    [method: string]: any;
  }

  export class Zalo {
    constructor(options?: ZaloOptions);
    login(credentials: ZaloCredentials): Promise<API>;
    loginQR(
      options?: { userAgent?: string; language?: string; qrPath?: string },
      callback?: LoginQRCallback,
    ): Promise<API>;
  }
}
