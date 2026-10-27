// Direct unit tests for the Baileys <-> BBP mapping helpers in
// src/whatsapp.ts (the fake-socket integration path is covered by
// bbp.test.js; these pin the segment shapes for media kinds the
// integration test does not exercise).

import { test } from "node:test";
import assert from "node:assert/strict";

const { mapUpsertMessage, buildSendPayload, jidUser, toJid } =
  await import("../src/whatsapp.js");

test("jid helpers strip device suffixes and build DM JIDs", () => {
  assert.equal(jidUser("12345:6@s.whatsapp.net"), "12345");
  assert.equal(jidUser("123@g.us"), "123");
  assert.equal(toJid("555"), "555@s.whatsapp.net");
  assert.equal(toJid("123@g.us"), "123@g.us");
});

test("sticker / voice / document / location / contact messages map to segments", () => {
  const base = { remoteJid: "111@s.whatsapp.net", fromMe: false };

  const sticker = mapUpsertMessage({
    key: { ...base, id: "s1" },
    message: { stickerMessage: { mimetype: "image/webp", url: "https://x/s.webp" } },
    messageTimestamp: 1700000000,
  });
  assert.deepEqual(sticker.message.segments, [
    {
      type: "sticker",
      media: { mime: "image/webp", url: "https://x/s.webp" },
      native_id: null,
      keyword: null,
    },
  ]);

  const voice = mapUpsertMessage({
    key: { ...base, id: "v1" },
    message: { audioMessage: { mimetype: "audio/ogg", seconds: 7 } },
    messageTimestamp: 1700000000,
  });
  // No url on the payload -> the media is referenced by native_id.
  assert.deepEqual(voice.message.segments, [
    { type: "voice", media: { mime: "audio/ogg", native_id: "v1" }, duration_ms: 7000 },
  ]);

  const doc = mapUpsertMessage({
    key: { ...base, id: "d1" },
    message: {
      documentMessage: { fileName: "report.pdf", mimetype: "application/pdf", url: "https://x/d" },
    },
    messageTimestamp: 1700000000,
  });
  assert.deepEqual(doc.message.segments, [
    { type: "file", media: { mime: "application/pdf", name: "report.pdf", url: "https://x/d" } },
  ]);

  const loc = mapUpsertMessage({
    key: { ...base, id: "l1" },
    message: {
      locationMessage: { degreesLatitude: 10.5, degreesLongitude: 106.6, name: "Saigon" },
    },
    messageTimestamp: 1700000000,
  });
  assert.deepEqual(loc.message.segments, [
    { type: "location", lat: 10.5, lon: 106.6, label: "Saigon" },
  ]);

  const contact = mapUpsertMessage({
    key: { ...base, id: "c1" },
    message: {
      contactMessage: {
        displayName: "An",
        vcard: "BEGIN:VCARD\nTEL;waid=84901234567:+84 901 234 567\nEND:VCARD",
      },
    },
    messageTimestamp: 1700000000,
  });
  assert.deepEqual(contact.message.segments, [
    { type: "contact", user_id: "84901234567", display_name: "An" },
  ]);
});

test("status broadcasts and empty messages are ignored", () => {
  assert.equal(
    mapUpsertMessage({
      key: { id: "x", remoteJid: "status@broadcast", fromMe: false },
      message: { conversation: "status" },
      messageTimestamp: 1700000000,
    }),
    null,
  );
  assert.equal(
    mapUpsertMessage({
      key: { id: "x", remoteJid: "111@s.whatsapp.net", fromMe: false },
      message: {},
      messageTimestamp: 1700000000,
    }),
    null,
  );
});

test("buildSendPayload: text + mention + reply quote", () => {
  const { body, quoted } = buildSendPayload(
    [
      { type: "reply", message_id: "q1", quote: [{ type: "text", text: "orig" }] },
      { type: "text", text: "answer" },
      { type: "mention", user_id: "333", display_name: null },
    ],
    "111@s.whatsapp.net",
  );
  assert.equal(body.text, "answer @333");
  assert.deepEqual(body.mentions, ["333@s.whatsapp.net"]);
  assert.equal(quoted.key.id, "q1");
  assert.equal(quoted.key.remoteJid, "111@s.whatsapp.net");
  assert.deepEqual(quoted.message, { conversation: "orig" });
});
