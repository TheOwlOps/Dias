#!/usr/bin/env node
"use strict";
var __create = Object.create;
var __defProp = Object.defineProperty;
var __defProps = Object.defineProperties;
var __getOwnPropDesc = Object.getOwnPropertyDescriptor;
var __getOwnPropDescs = Object.getOwnPropertyDescriptors;
var __getOwnPropNames = Object.getOwnPropertyNames;
var __getOwnPropSymbols = Object.getOwnPropertySymbols;
var __getProtoOf = Object.getPrototypeOf;
var __hasOwnProp = Object.prototype.hasOwnProperty;
var __propIsEnum = Object.prototype.propertyIsEnumerable;
var __defNormalProp = (obj, key, value) => key in obj ? __defProp(obj, key, { enumerable: true, configurable: true, writable: true, value }) : obj[key] = value;
var __spreadValues = (a, b) => {
  for (var prop in b || (b = {}))
    if (__hasOwnProp.call(b, prop))
      __defNormalProp(a, prop, b[prop]);
  if (__getOwnPropSymbols)
    for (var prop of __getOwnPropSymbols(b)) {
      if (__propIsEnum.call(b, prop))
        __defNormalProp(a, prop, b[prop]);
    }
  return a;
};
var __spreadProps = (a, b) => __defProps(a, __getOwnPropDescs(b));
var __export = (target, all) => {
  for (var name in all)
    __defProp(target, name, { get: all[name], enumerable: true });
};
var __copyProps = (to, from, except, desc) => {
  if (from && typeof from === "object" || typeof from === "function") {
    for (let key of __getOwnPropNames(from))
      if (!__hasOwnProp.call(to, key) && key !== except)
        __defProp(to, key, { get: () => from[key], enumerable: !(desc = __getOwnPropDesc(from, key)) || desc.enumerable });
  }
  return to;
};
var __toESM = (mod, isNodeMode, target) => (target = mod != null ? __create(__getProtoOf(mod)) : {}, __copyProps(
  // If the importer is in node compatibility mode or this is not an ESM
  // file that has been converted to a CommonJS file using a Babel-
  // compatible transform (i.e. "__esModule" has not been set), then set
  // "default" to the CommonJS "module.exports" for node compatibility.
  isNodeMode || !mod || !mod.__esModule ? __defProp(target, "default", { value: mod, enumerable: true }) : target,
  mod
));
var __toCommonJS = (mod) => __copyProps(__defProp({}, "__esModule", { value: true }), mod);
var __async = (__this, __arguments, generator) => {
  return new Promise((resolve, reject) => {
    var fulfilled = (value) => {
      try {
        step(generator.next(value));
      } catch (e) {
        reject(e);
      }
    };
    var rejected = (value) => {
      try {
        step(generator.throw(value));
      } catch (e) {
        reject(e);
      }
    };
    var step = (x) => x.done ? resolve(x.value) : Promise.resolve(x.value).then(fulfilled, rejected);
    step((generator = generator.apply(__this, __arguments)).next());
  });
};

// src/index.ts
var index_exports = {};
__export(index_exports, {
  createServer: () => createServer,
  getEnvironmentVariables: () => getEnvironmentVariables,
  getStartupLogEntry: () => getStartupLogEntry
});
module.exports = __toCommonJS(index_exports);
var import_fs = __toESM(require("fs"));
var import_axios = __toESM(require("axios"));
var import_path = __toESM(require("path"));
var import_promises = require("timers/promises");
var import_server = require("@modelcontextprotocol/sdk/server/index.js");
var import_stdio = require("@modelcontextprotocol/sdk/server/stdio.js");
var import_types = require("@modelcontextprotocol/sdk/types.js");
var import_zod = require("zod");
var InfisicalAuthMethod = /* @__PURE__ */ ((InfisicalAuthMethod2) => {
  InfisicalAuthMethod2["UniversalAuth"] = "universal-auth";
  InfisicalAuthMethod2["TokenAuth"] = "access-token";
  return InfisicalAuthMethod2;
})(InfisicalAuthMethod || {});
var AvailableTools = /* @__PURE__ */ ((AvailableTools2) => {
  AvailableTools2["CreateSecret"] = "create-secret";
  AvailableTools2["DeleteSecret"] = "delete-secret";
  AvailableTools2["UpdateSecret"] = "update-secret";
  AvailableTools2["ListSecrets"] = "list-secrets";
  AvailableTools2["GetSecret"] = "get-secret";
  AvailableTools2["CreateProject"] = "create-project";
  AvailableTools2["CreateEnvironment"] = "create-environment";
  AvailableTools2["CreateFolder"] = "create-folder";
  AvailableTools2["ListFolders"] = "list-folders";
  AvailableTools2["InviteMembersToProject"] = "invite-members-to-project";
  AvailableTools2["ListProjects"] = "list-projects";
  return AvailableTools2;
})(AvailableTools || {});
var ALL_TOOLS = Object.values(AvailableTools);
var ALL_TOOLS_KEYWORD = "all";
var PROJECT_TYPES = [
  "secret-manager",
  "cert-manager",
  "kms",
  "secret-scanning",
  "pam"
];
var LIST_PROJECT_TYPES = [...PROJECT_TYPES, "all"];
var CREATE_PROJECT_TYPES = [
  "secret-manager",
  "cert-manager",
  "kms",
  "secret-scanning"
];
var MASKED_VALUE = "<masked>";
var stringBoolean = (defaultValue) => import_zod.z.string().trim().toLowerCase().optional().transform((val, ctx) => {
  if (!val) return defaultValue;
  if (val === "true") return true;
  if (val === "false") return false;
  ctx.addIssue({
    code: import_zod.z.ZodIssueCode.custom,
    message: `must be "true" or "false", received "${val}"`
  });
  return import_zod.z.NEVER;
});
var packageJson = JSON.parse(
  import_fs.default.readFileSync(import_path.default.join(__dirname, "../package.json"), "utf-8")
);
var USER_AGENT = `infisical-mcp-server/${packageJson.version}`;
var getEnvironmentVariables = (source = process.env) => {
  const envSchema = import_zod.z.object({
    INFISICAL_AUTH_METHOD: import_zod.z.nativeEnum(InfisicalAuthMethod).default("universal-auth" /* UniversalAuth */),
    INFISICAL_TOKEN: import_zod.z.string().trim().min(1).optional(),
    INFISICAL_UNIVERSAL_AUTH_CLIENT_ID: import_zod.z.string().trim().min(1).optional(),
    INFISICAL_UNIVERSAL_AUTH_CLIENT_SECRET: import_zod.z.string().trim().min(1).optional(),
    INFISICAL_HOST_URL: import_zod.z.string().url().default("https://app.infisical.com").transform((url) => {
      const parsed = new URL(url);
      parsed.pathname = parsed.pathname.replace(/\/+$/, "").replace(/\/api$/, "");
      return parsed.toString().replace(/\/+$/, "");
    }),
    INFISICAL_ENABLED_TOOLS: import_zod.z.string().trim().optional().transform((val, ctx) => {
      if (val === void 0) return [...ALL_TOOLS];
      const requested = val.split(",").map((name) => name.trim()).filter(Boolean);
      if (requested.includes(ALL_TOOLS_KEYWORD)) {
        if (requested.length > 1) {
          ctx.addIssue({
            code: import_zod.z.ZodIssueCode.custom,
            message: `INFISICAL_ENABLED_TOOLS can be "${ALL_TOOLS_KEYWORD}" or a list of tools, not both.`
          });
          return import_zod.z.NEVER;
        }
        return [...ALL_TOOLS];
      }
      const unknown = requested.filter(
        (name) => !ALL_TOOLS.includes(name)
      );
      if (unknown.length) {
        ctx.addIssue({
          code: import_zod.z.ZodIssueCode.custom,
          message: `INFISICAL_ENABLED_TOOLS contains unknown tool(s): ${unknown.join(", ")}. Valid tools are: ${ALL_TOOLS.join(", ")}, or "${ALL_TOOLS_KEYWORD}" on its own.`
        });
        return import_zod.z.NEVER;
      }
      if (!requested.length) {
        ctx.addIssue({
          code: import_zod.z.ZodIssueCode.custom,
          message: `INFISICAL_ENABLED_TOOLS was set but lists no tools. Omit it, or set it to "${ALL_TOOLS_KEYWORD}", to expose every tool.`
        });
        return import_zod.z.NEVER;
      }
      return requested;
    }),
    INFISICAL_MASK_SECRET_VALUES: stringBoolean(true),
    INFISICAL_AUDIT_LOG: stringBoolean(true)
  }).superRefine((data, ctx) => {
    const missingClientIdOrClientSecret = !data.INFISICAL_UNIVERSAL_AUTH_CLIENT_ID || !data.INFISICAL_UNIVERSAL_AUTH_CLIENT_SECRET;
    const missingToken = !data.INFISICAL_TOKEN;
    switch (data.INFISICAL_AUTH_METHOD) {
      case "universal-auth" /* UniversalAuth */:
        if (missingClientIdOrClientSecret) {
          ctx.addIssue({
            code: import_zod.z.ZodIssueCode.custom,
            message: "Authentication method is set to universal auth, but INFISICAL_UNIVERSAL_AUTH_CLIENT_ID or INFISICAL_UNIVERSAL_AUTH_CLIENT_SECRET is not set"
          });
        }
        break;
      case "access-token" /* TokenAuth */:
        if (missingToken) {
          ctx.addIssue({
            code: import_zod.z.ZodIssueCode.custom,
            message: "Authentication method is set to token auth, but INFISICAL_TOKEN is not set"
          });
        }
        break;
      default:
        ctx.addIssue({
          code: import_zod.z.ZodIssueCode.custom,
          message: `Unsupported authentication method: ${data.INFISICAL_AUTH_METHOD}`
        });
        break;
    }
  }).parse(source);
  return envSchema;
};
var TOKEN_RENEWAL_MARGIN_MS = 60 * 1e3;
var TOKEN_RENEWAL_RETRY_MS = 10 * 1e3;
var getTokenTimes = (expiresIn, requestedAt) => {
  if (!expiresIn || expiresIn <= 0) {
    return { renewAt: void 0, expiresAt: void 0 };
  }
  const lifetimeMs = expiresIn * 1e3;
  const marginMs = Math.min(TOKEN_RENEWAL_MARGIN_MS, lifetimeMs / 2);
  return {
    renewAt: requestedAt + lifetimeMs - marginMs,
    expiresAt: requestedAt + lifetimeMs
  };
};
var API_TIMEOUT_MS = 10 * 1e3;
var API_MAX_RETRIES = 4;
var API_RETRY_DELAY_MS = 1e3;
var textResult = (text) => ({ content: [{ type: "text", text }] });
var PENDING_APPROVAL = Symbol("pendingApproval");
var RESOLVED_LOCATION = Symbol("resolvedLocation");
var pendingApproval = ({ id, slug, status }) => __spreadValues({
  [PENDING_APPROVAL]: true
}, textResult(
  `The change was not applied yet. This environment requires approval for secret changes, so it is waiting in a change request: ${JSON.stringify({ id, slug, status }, null, 3)}`
));
var ToolNotEnabledError = class extends import_types.McpError {
  constructor(message) {
    super(import_types.ErrorCode.InvalidParams, message);
  }
};
var ApiRequestError = class extends Error {
  constructor(message, status, apiMessage) {
    super(message);
    this.status = status;
    this.apiMessage = apiMessage;
  }
};
var isRouteNotFound = (err) => err instanceof ApiRequestError && err.status === 404 && (err.apiMessage === void 0 || /^Route \S+ not found/.test(err.apiMessage));
var secretLocation = (data) => ({
  projectId: data.projectId,
  environment: data.environmentSlug,
  secretPath: data.secretPath
});
var V3_FIELD_NAMES = {
  projectId: "workspaceId"
};
var toV3Fields = (fields) => {
  var _a;
  const renamed = {};
  for (const key of Object.keys(fields)) {
    renamed[(_a = V3_FIELD_NAMES[key]) != null ? _a : key] = fields[key];
  }
  return renamed;
};
var isUnauthorized = (err) => err instanceof ApiRequestError && err.status === 401;
var toProject = (workspace) => {
  var _a;
  return {
    hasDeleteProtection: workspace.hasDeleteProtection,
    id: workspace.id,
    name: workspace.name,
    orgId: workspace.orgId,
    slug: workspace.slug,
    type: workspace.type,
    environments: ((_a = workspace.environments) != null ? _a : []).map(({ id, name, slug }) => ({
      name,
      slug,
      id
    }))
  };
};
var inSecretFields = (location) => ({
  projectId: location.projectId,
  environmentSlug: location.environment
});
var LocationNotFoundError = class extends Error {
};
var isLocationNotFound = (err) => {
  var _a;
  return err instanceof ApiRequestError && err.status === 404 && /\b(project|environment)\b.*?\bnot found\b/i.test((_a = err.apiMessage) != null ? _a : "");
};
var MAX_PROJECTS_IN_ERROR = 25;
var describeProject = (project) => `"${project.name}" (ID ${project.id}, slug ${project.slug})`;
var errorHint = (err, args) => {
  var _a;
  if (err.status !== 404 || !err.apiMessage) return void 0;
  if (/^Folder with path .* not found/i.test(err.apiMessage)) {
    return "Call list-folders to see the folders that exist, or create-folder to create this one.";
  }
  if (/^Secret (with name .* )?not found/i.test(err.apiMessage)) {
    return `There is no secret "${args == null ? void 0 : args.secretName}" in folder "${(_a = args == null ? void 0 : args.secretPath) != null ? _a : "/"}" of environment "${args == null ? void 0 : args.environmentSlug}". Call list-secrets to see the secrets there.`;
  }
  return void 0;
};
var formatApiMessage = (message) => {
  if (message === void 0 || typeof message === "string") return message;
  if (!Array.isArray(message)) return JSON.stringify(message);
  return message.map(
    (issue) => {
      var _a;
      return (issue == null ? void 0 : issue.message) === void 0 ? JSON.stringify(issue) : ((_a = issue.path) == null ? void 0 : _a.length) ? `${issue.path.join(".")}: ${issue.message}` : issue.message;
    }
  ).join("; ");
};
var throwIfCancelled = (signal) => {
  if (signal == null ? void 0 : signal.aborted) throw new Error("The client cancelled the call");
};
var writeLog = (entry) => {
  process.stderr.write(
    `${JSON.stringify(__spreadValues({ time: (/* @__PURE__ */ new Date()).toISOString() }, entry))}
`
  );
};
var AUDITED_ARGUMENTS = [
  "projectId",
  "projectName",
  "slug",
  "type",
  "environmentSlug",
  "environment",
  "secretPath",
  "path",
  "secretName",
  "newSecretName",
  "name",
  "emails",
  "usernames",
  "roleSlugs"
];
var auditedArguments = (args) => {
  const audited = {};
  for (const key of AUDITED_ARGUMENTS) {
    const value = args == null ? void 0 : args[key];
    const isLoggable = typeof value === "string" || typeof value === "number" || typeof value === "boolean" || Array.isArray(value) && value.every((item) => typeof item === "string");
    if (isLoggable) {
      audited[key] = value;
    }
  }
  return audited;
};
var pathSegmentSchema = (label) => import_zod.z.string().refine(
  (value) => value.trim() !== "" && value !== "." && value !== "..",
  `${label} cannot be blank, "." or ".."`
);
var secretNameSchema = pathSegmentSchema("Secret name");
var booleanArgument = (defaultValue) => import_zod.z.preprocess(
  (value) => value === "true" ? true : value === "false" ? false : value,
  import_zod.z.boolean().default(defaultValue)
);
var numberArgument = import_zod.z.preprocess(
  (value) => typeof value === "string" && value.trim() !== "" && !Number.isNaN(Number(value)) ? Number(value) : value,
  import_zod.z.number().optional()
);
var PROJECT_ID_DESCRIPTION = "The ID of the project, from list-projects. A project slug or exact project name also works.";
var ENVIRONMENT_DESCRIPTION = "The slug of the environment, such as dev, staging or prod. list-projects shows each project's environments. An environment name such as Production also works.";
var SECRET_PATH_DESCRIPTION = 'The folder path, such as "/" for the root or "/backend/api" for a nested folder. Defaults to "/".';
var EXPAND_REFERENCES_DESCRIPTION = "Replace references to other secrets, such as ${DB_HOST}, with their values (Defaults to true)";
var stringArray = (description) => ({
  type: "array",
  items: { type: "string" },
  description
});
var SERVER_INSTRUCTIONS = [
  'Infisical stores secrets in projects. Each project has environments, usually dev, staging and prod, and each environment holds folders addressed by path: "/" is the root and "/backend/api" a nested folder.',
  "Call list-projects first to find a project's ID and its environment slugs. Tools also accept a project slug or exact name in place of the ID, and an environment name in place of its slug.",
  "list-secrets returns the secrets directly in one folder. Set recursive to true to include every folder below it, or call list-folders to see which folders exist."
].join("\n\n");
var createSecretSchema = {
  zod: import_zod.z.object({
    projectId: import_zod.z.string(),
    environmentSlug: import_zod.z.string(),
    secretName: secretNameSchema,
    secretValue: import_zod.z.string().optional(),
    secretPath: import_zod.z.string().default("/")
  }),
  capability: {
    name: "create-secret" /* CreateSecret */,
    annotations: {
      title: "Create secret",
      readOnlyHint: false,
      destructiveHint: false,
      idempotentHint: false
    },
    description: "Create a new secret in a project environment. It goes in the root folder, which always exists, unless secretPath names another folder; create that folder with create-folder first. Fails if a secret with that name already exists there; use update-secret to change it.",
    inputSchema: {
      type: "object",
      properties: {
        projectId: {
          type: "string",
          description: PROJECT_ID_DESCRIPTION
        },
        environmentSlug: {
          type: "string",
          description: ENVIRONMENT_DESCRIPTION
        },
        secretName: {
          type: "string",
          description: "The name of the secret, such as DATABASE_URL"
        },
        secretValue: {
          type: "string",
          description: "The value of the secret. Defaults to an empty value"
        },
        secretPath: {
          type: "string",
          description: SECRET_PATH_DESCRIPTION
        }
      },
      required: ["projectId", "environmentSlug", "secretName"]
    }
  }
};
var deleteSecretSchema = {
  zod: import_zod.z.object({
    projectId: import_zod.z.string(),
    environmentSlug: import_zod.z.string(),
    secretPath: import_zod.z.string().default("/"),
    secretName: secretNameSchema
  }),
  capability: {
    name: "delete-secret" /* DeleteSecret */,
    annotations: {
      title: "Delete secret",
      readOnlyHint: false,
      destructiveHint: true,
      idempotentHint: true
    },
    description: "Delete a secret from one environment and folder. To remove a secret everywhere, call it once per environment.",
    inputSchema: {
      type: "object",
      properties: {
        projectId: {
          type: "string",
          description: PROJECT_ID_DESCRIPTION
        },
        environmentSlug: {
          type: "string",
          description: ENVIRONMENT_DESCRIPTION
        },
        secretPath: {
          type: "string",
          description: SECRET_PATH_DESCRIPTION
        },
        secretName: {
          type: "string",
          description: "The name of the secret to delete"
        }
      },
      required: ["projectId", "environmentSlug", "secretName"]
    }
  }
};
var updateSecretSchema = {
  zod: import_zod.z.object({
    projectId: import_zod.z.string(),
    environmentSlug: import_zod.z.string(),
    secretName: secretNameSchema,
    // a rename to such a name would leave the secret unreachable by these tools
    newSecretName: secretNameSchema.optional(),
    secretValue: import_zod.z.string().optional(),
    secretPath: import_zod.z.string().default("/")
  }),
  capability: {
    name: "update-secret" /* UpdateSecret */,
    annotations: {
      title: "Update secret",
      readOnlyHint: false,
      destructiveHint: true,
      idempotentHint: true
    },
    description: "Change an existing secret's value, rename it, or both in one call. Fields left out keep their current value.",
    inputSchema: {
      type: "object",
      properties: {
        projectId: {
          type: "string",
          description: PROJECT_ID_DESCRIPTION
        },
        environmentSlug: {
          type: "string",
          description: ENVIRONMENT_DESCRIPTION
        },
        secretName: {
          type: "string",
          description: "The current name of the secret"
        },
        newSecretName: {
          type: "string",
          description: "Set to rename the secret. Leave out to keep its name"
        },
        secretValue: {
          type: "string",
          description: "The new value. Leave out to keep the current value"
        },
        secretPath: {
          type: "string",
          description: SECRET_PATH_DESCRIPTION
        }
      },
      required: ["projectId", "environmentSlug", "secretName"]
    }
  }
};
var listSecretsSchema = {
  zod: import_zod.z.object({
    projectId: import_zod.z.string(),
    environmentSlug: import_zod.z.string(),
    secretPath: import_zod.z.string().default("/"),
    recursive: booleanArgument(false),
    expandSecretReferences: booleanArgument(true),
    includeImports: booleanArgument(true)
  }),
  capability: {
    name: "list-secrets" /* ListSecrets */,
    annotations: {
      title: "List secrets",
      readOnlyHint: true,
      destructiveHint: false,
      idempotentHint: true
    },
    description: "List the secrets in one folder of a project environment, the root folder by default. Secrets in subfolders are left out unless recursive is true; list-folders shows which folders exist.",
    inputSchema: {
      type: "object",
      properties: {
        projectId: {
          type: "string",
          description: PROJECT_ID_DESCRIPTION
        },
        environmentSlug: {
          type: "string",
          description: ENVIRONMENT_DESCRIPTION
        },
        secretPath: {
          type: "string",
          description: SECRET_PATH_DESCRIPTION
        },
        recursive: {
          type: "boolean",
          description: "Also list the secrets in every folder below secretPath, each with its secretPath (Defaults to false)"
        },
        expandSecretReferences: {
          type: "boolean",
          description: EXPAND_REFERENCES_DESCRIPTION
        },
        includeImports: {
          type: "boolean",
          description: "Also return the secrets this folder imports from other environments or folders (Defaults to true)"
        }
      },
      required: ["projectId", "environmentSlug"]
    }
  }
};
var getSecretSchema = {
  zod: import_zod.z.object({
    secretName: secretNameSchema,
    projectId: import_zod.z.string(),
    environmentSlug: import_zod.z.string(),
    secretPath: import_zod.z.string().default("/"),
    expandSecretReferences: booleanArgument(true),
    includeImports: booleanArgument(true)
  }),
  capability: {
    name: "get-secret" /* GetSecret */,
    annotations: {
      title: "Get secret",
      readOnlyHint: true,
      destructiveHint: false,
      idempotentHint: true
    },
    description: "Get one secret, with its value, by name.",
    inputSchema: {
      type: "object",
      properties: {
        secretName: {
          type: "string",
          description: "The name of the secret to get"
        },
        projectId: {
          type: "string",
          description: PROJECT_ID_DESCRIPTION
        },
        environmentSlug: {
          type: "string",
          description: ENVIRONMENT_DESCRIPTION
        },
        secretPath: {
          type: "string",
          description: SECRET_PATH_DESCRIPTION
        },
        expandSecretReferences: {
          type: "boolean",
          description: EXPAND_REFERENCES_DESCRIPTION
        },
        includeImports: {
          type: "boolean",
          description: "Whether to include secret imports. If the secret isn't found, it will try to find a secret in a secret import that matches the requested secret name (Defaults to true)"
        }
      },
      required: ["projectId", "environmentSlug", "secretName"]
    }
  }
};
var createProjectSchema = {
  zod: import_zod.z.object({
    projectName: import_zod.z.string(),
    type: import_zod.z.enum(CREATE_PROJECT_TYPES).default("secret-manager"),
    description: import_zod.z.string().optional(),
    slug: import_zod.z.string().optional(),
    projectTemplate: import_zod.z.string().optional(),
    kmsKeyId: import_zod.z.string().optional()
  }),
  capability: {
    name: "create-project" /* CreateProject */,
    annotations: {
      title: "Create project",
      readOnlyHint: false,
      destructiveHint: false,
      idempotentHint: false
    },
    description: "Create a new project. Projects store secrets unless another type is given, and a secret-manager project starts with the environments dev, staging and prod. The response has the new project's ID and environment slugs, which the other tools take. Infisical allows several projects with the same name, so check list-projects first rather than creating a project again.",
    inputSchema: {
      type: "object",
      properties: {
        projectName: {
          type: "string",
          description: "The name of the project"
        },
        type: {
          type: "string",
          enum: [...CREATE_PROJECT_TYPES],
          description: "What the project is for. Defaults to secret-manager, for storing secrets. cert-manager is for certificates and PKI, kms for managing encryption keys with Infisical KMS, and secret-scanning for scanning code for leaked secrets (one per organization)."
        },
        description: {
          type: "string",
          description: "A description of the project"
        },
        slug: {
          type: "string",
          description: "A URL-friendly identifier of lowercase letters, numbers and hyphens. When left out, Infisical generates one from the name with a random suffix"
        },
        projectTemplate: {
          type: "string",
          description: "The name of a project template to create the project from. Leave out unless the user names one; templates need a paid plan"
        },
        kmsKeyId: {
          type: "string",
          description: "The ID of an existing KMS key to encrypt this project's data with. Leave out to use Infisical's default key. This does not create a key"
        }
      },
      required: ["projectName"]
    }
  }
};
var createEnvironmentSchema = {
  zod: import_zod.z.object({
    projectId: pathSegmentSchema("Project ID"),
    name: import_zod.z.string(),
    slug: import_zod.z.string(),
    position: numberArgument
  }),
  capability: {
    name: "create-environment" /* CreateEnvironment */,
    annotations: {
      title: "Create environment",
      readOnlyHint: false,
      destructiveHint: false,
      idempotentHint: false
    },
    description: "Add an environment, such as QA, to a project. It starts empty; copy secrets into it with create-secret.",
    inputSchema: {
      type: "object",
      properties: {
        projectId: {
          type: "string",
          description: PROJECT_ID_DESCRIPTION
        },
        name: {
          type: "string",
          description: "The display name of the environment, such as QA"
        },
        slug: {
          type: "string",
          description: "The slug the other tools use for the environment, such as qa. Lowercase letters, numbers and hyphens"
        },
        position: {
          type: "number",
          description: "Where the environment appears in the project's list. Defaults to last"
        }
      },
      required: ["projectId", "name", "slug"]
    }
  }
};
var createFolderSchema = {
  zod: import_zod.z.object({
    description: import_zod.z.string().optional(),
    environmentSlug: import_zod.z.string().optional(),
    // the name earlier versions advertised, still accepted so existing
    // prompts and clients keep working
    environment: import_zod.z.string().optional(),
    name: import_zod.z.string(),
    path: import_zod.z.string().default("/"),
    projectId: import_zod.z.string()
  }).refine((data) => {
    var _a;
    return ((_a = data.environmentSlug) != null ? _a : data.environment) !== void 0;
  }, {
    message: "Invalid input: expected string, received undefined",
    path: ["environmentSlug"]
  }),
  capability: {
    name: "create-folder" /* CreateFolder */,
    annotations: {
      title: "Create folder",
      readOnlyHint: false,
      destructiveHint: false,
      idempotentHint: false
    },
    description: 'Create a folder in a project environment. To create /backend/workers, pass path "/backend" and name "workers"; a missing parent folder such as /backend is created too.',
    inputSchema: {
      type: "object",
      properties: {
        projectId: {
          type: "string",
          description: PROJECT_ID_DESCRIPTION
        },
        environmentSlug: {
          type: "string",
          description: ENVIRONMENT_DESCRIPTION
        },
        name: {
          type: "string",
          description: "The name of the new folder, without slashes. Letters, numbers, dashes and underscores"
        },
        path: {
          type: "string",
          description: 'The path of the parent folder to create it in. Defaults to "/", the root'
        },
        description: {
          type: "string",
          description: "A description of the folder"
        }
      },
      required: ["projectId", "environmentSlug", "name"]
    }
  }
};
var listFoldersSchema = {
  zod: import_zod.z.object({
    projectId: import_zod.z.string(),
    environmentSlug: import_zod.z.string(),
    path: import_zod.z.string().default("/"),
    recursive: booleanArgument(false)
  }),
  capability: {
    name: "list-folders" /* ListFolders */,
    annotations: {
      title: "List folders",
      readOnlyHint: true,
      destructiveHint: false,
      idempotentHint: true
    },
    description: "List the folders in a project environment, each with the full path that secretPath takes.",
    inputSchema: {
      type: "object",
      properties: {
        projectId: {
          type: "string",
          description: PROJECT_ID_DESCRIPTION
        },
        environmentSlug: {
          type: "string",
          description: ENVIRONMENT_DESCRIPTION
        },
        path: {
          type: "string",
          description: 'The folder to list the folders of. Defaults to "/", the root'
        },
        recursive: {
          type: "boolean",
          description: "Also list every folder nested below path (Defaults to false)"
        }
      },
      required: ["projectId", "environmentSlug"]
    }
  }
};
var listProjectsSchema = {
  zod: import_zod.z.object({
    type: import_zod.z.enum(LIST_PROJECT_TYPES).default("all"),
    search: import_zod.z.string().optional()
  }),
  capability: {
    name: "list-projects" /* ListProjects */,
    annotations: {
      title: "List projects",
      readOnlyHint: true,
      destructiveHint: false,
      idempotentHint: true
    },
    description: "List the projects this server can access, with each project's ID, name, slug, type and environments. Call this first to find the projectId and environment slugs the other tools take.",
    inputSchema: {
      type: "object",
      properties: {
        type: {
          type: "string",
          enum: [...LIST_PROJECT_TYPES],
          description: "Only list projects of this type. Defaults to all, which lists every project."
        },
        search: {
          type: "string",
          description: "Only list projects whose name or slug contains this text, ignoring case"
        }
      }
    }
  }
};
var inviteMembersToProjectSchema = {
  zod: import_zod.z.object({
    projectId: pathSegmentSchema("Project ID"),
    // the cap Infisical puts on an org invite. a bound also lets zod refuse
    // an oversized array before it checks every element
    emails: import_zod.z.array(import_zod.z.string()).max(100).optional(),
    usernames: import_zod.z.array(import_zod.z.string()).max(100).optional(),
    roleSlugs: import_zod.z.array(import_zod.z.string()).max(100).optional()
  }),
  capability: {
    name: "invite-members-to-project" /* InviteMembersToProject */,
    annotations: {
      title: "Invite members to project",
      readOnlyHint: false,
      destructiveHint: false,
      idempotentHint: false
    },
    description: "Add users to a project with one or more roles. Users who are not yet in the organization are invited to it by email. Users who are already members of the project are left as they are.",
    inputSchema: {
      type: "object",
      properties: {
        projectId: {
          type: "string",
          description: PROJECT_ID_DESCRIPTION
        },
        emails: stringArray(
          "The email addresses of the users to add. Either emails or usernames must be provided."
        ),
        usernames: stringArray(
          "The usernames of the users to add. Either emails or usernames must be provided."
        ),
        roleSlugs: stringArray(
          "The roles to give them. The built-in roles are admin, member, viewer and no-access, and a project can define custom roles. Defaults to member."
        )
      },
      required: ["projectId"]
    }
  }
};
var allCapabilities = [
  createSecretSchema.capability,
  deleteSecretSchema.capability,
  updateSecretSchema.capability,
  listSecretsSchema.capability,
  getSecretSchema.capability,
  createProjectSchema.capability,
  createEnvironmentSchema.capability,
  createFolderSchema.capability,
  listFoldersSchema.capability,
  inviteMembersToProjectSchema.capability,
  listProjectsSchema.capability
];
var createServer = (env, {
  log = writeLog,
  requestTimeoutMs = API_TIMEOUT_MS,
  retryDelayMs = API_RETRY_DELAY_MS
} = {}) => {
  let isAuthenticated = false;
  let accessToken;
  let renewTokenAt;
  let tokenExpiresAt;
  let pendingLogin;
  const useToken = (token, requestedAt) => {
    const { renewAt, expiresAt } = getTokenTimes(token.expiresIn, requestedAt);
    accessToken = token.accessToken;
    renewTokenAt = renewAt;
    tokenExpiresAt = expiresAt;
  };
  const logIn = () => __async(void 0, null, function* () {
    switch (env.INFISICAL_AUTH_METHOD) {
      case "universal-auth" /* UniversalAuth */: {
        const requestedAt = Date.now();
        const login = yield apiRequest("POST", "/v1/auth/universal-auth/login", {
          data: {
            clientId: env.INFISICAL_UNIVERSAL_AUTH_CLIENT_ID,
            clientSecret: env.INFISICAL_UNIVERSAL_AUTH_CLIENT_SECRET
          },
          withoutToken: true,
          // a second login only issues another token
          idempotent: true
        });
        useToken(login, requestedAt);
        break;
      }
      case "access-token" /* TokenAuth */:
        accessToken = env.INFISICAL_TOKEN;
        break;
      default:
        throw new Error(
          `Unsupported authentication method: ${env.INFISICAL_AUTH_METHOD}`
        );
    }
    isAuthenticated = true;
  });
  const renewToken = () => __async(void 0, null, function* () {
    const requestedAt = Date.now();
    const renewed = yield apiRequest("POST", "/v1/auth/token/renew", {
      data: { accessToken },
      withoutToken: true,
      idempotent: true
    });
    useToken(renewed, requestedAt);
  });
  const renewOrLogIn = () => __async(void 0, null, function* () {
    try {
      yield renewToken();
      return;
    } catch (e) {
    }
    try {
      yield logIn();
    } catch (err) {
      const now = Date.now();
      if (tokenExpiresAt === void 0 || now >= tokenExpiresAt) throw err;
      renewTokenAt = Math.min(now + TOKEN_RENEWAL_RETRY_MS, tokenExpiresAt);
      safeLog({
        level: "warn",
        event: "token_renewal_failed",
        message: `Could not renew the access token or log in again, so the current token is used until it expires: ${err.message}`
      });
    }
  });
  const handleAuthentication = () => __async(void 0, null, function* () {
    const isRenewalDue = renewTokenAt !== void 0 && Date.now() >= renewTokenAt;
    if (isAuthenticated && !isRenewalDue) {
      return;
    }
    if (!pendingLogin) {
      pendingLogin = (() => __async(void 0, null, function* () {
        try {
          yield isAuthenticated ? renewOrLogIn() : logIn();
        } finally {
          pendingLogin = void 0;
        }
      }))();
    }
    yield pendingLogin;
  });
  const maskSecret = (secret) => {
    if (!env.INFISICAL_MASK_SECRET_VALUES || secret.secretValue === void 0) {
      return secret;
    }
    return __spreadProps(__spreadValues({}, secret), { secretValue: MASKED_VALUE });
  };
  const apiUrl = (route) => `${env.INFISICAL_HOST_URL}/api${route}`;
  const apiRequest = (_0, _1, _2, _3) => __async(void 0, [_0, _1, _2, _3], function* (method, route, { params, data, withoutToken, idempotent }, signal) {
    var _a, _b;
    const isRead = method === "GET";
    for (let attempt = 0; ; attempt++) {
      throwIfCancelled(signal);
      try {
        const res = yield import_axios.default.request({
          method,
          url: apiUrl(route),
          params,
          data,
          signal: isRead ? signal : void 0,
          timeout: requestTimeoutMs,
          headers: __spreadValues({
            "User-Agent": USER_AGENT
          }, !withoutToken && { Authorization: `Bearer ${accessToken}` })
        });
        return res.data;
      } catch (err) {
        if (!import_axios.default.isAxiosError(err)) throw err;
        const isRetryable = !import_axios.default.isCancel(err) && (((_a = err.response) == null ? void 0 : _a.status) === 429 || (isRead || idempotent) && err.response === void 0);
        if (isRetryable && attempt < API_MAX_RETRIES) {
          const delay = retryDelayMs * 2 ** attempt;
          const jitter = (Math.random() * 2 - 1) * delay * 0.2;
          try {
            yield (0, import_promises.setTimeout)(delay + jitter, void 0, { signal });
          } catch (e) {
            throwIfCancelled(signal);
          }
          continue;
        }
        if (!err.response) throw new Error(err.message);
        const apiMessage = formatApiMessage(
          (_b = err.response.data) == null ? void 0 : _b.message
        );
        throw new ApiRequestError(
          `Infisical API returned ${err.response.status}: ${apiMessage != null ? apiMessage : err.message}`,
          err.response.status,
          apiMessage
        );
      }
    }
  });
  const safeLog = (entry) => {
    try {
      log(entry);
    } catch (e) {
    }
  };
  let useV3SecretRoutes = false;
  let loggedV3Fallback = false;
  const secretRequest = (_0, _1, _2, _3) => __async(void 0, [_0, _1, _2, _3], function* (method, secretName, { params, data }, signal) {
    const name = secretName === void 0 ? "" : `/${encodeURIComponent(secretName)}`;
    if (!useV3SecretRoutes) {
      try {
        return yield apiRequest(
          method,
          `/v4/secrets${name}`,
          { params, data },
          signal
        );
      } catch (err) {
        if (!isRouteNotFound(err)) throw err;
        const saidByInfisical = err.apiMessage !== void 0;
        if (saidByInfisical) useV3SecretRoutes = true;
        if (!loggedV3Fallback) {
          loggedV3Fallback = true;
          safeLog({
            level: "warn",
            event: "secrets_api_fallback",
            message: saidByInfisical ? "Infisical has no v4 secrets API, so the secret tools use the deprecated v3 routes. Upgrade to v0.150.0 or later." : "Infisical answered the v4 secrets route with a 404 page instead of an API error, so the call used the deprecated v3 route. Self-hosted versions up to v0.100.0 answer that way; on a newer version, check whether a proxy in front of Infisical sent the 404."
          });
        }
      }
    }
    return apiRequest(
      method,
      `/v3/secrets/raw${name}`,
      { params: params && toV3Fields(params), data: data && toV3Fields(data) },
      signal
    );
  });
  const secretReadParams = (data) => __spreadProps(__spreadValues({}, secretLocation(data)), {
    expandSecretReferences: String(data.expandSecretReferences),
    // v4 reads includeImports, but read include_imports until v0.158.3, as v3
    // still does. both are sent, and each version ignores the one it does not
    // read
    includeImports: String(data.includeImports),
    include_imports: String(data.includeImports),
    viewSecretValue: String(!env.INFISICAL_MASK_SECRET_VALUES)
  });
  const resolveLocation = (location, signal) => __async(void 0, null, function* () {
    var _a, _b, _c;
    const { workspaces } = yield apiRequest(
      "GET",
      "/v1/workspace",
      {},
      signal
    );
    const wanted = location.projectId.trim();
    const named = workspaces.filter(
      (workspace) => workspace.name.toLowerCase() === wanted.toLowerCase()
    );
    const project = (_a = workspaces.find(
      (workspace) => workspace.id === wanted || workspace.slug === wanted
    )) != null ? _a : named.length === 1 ? named[0] : void 0;
    if (!project && named.length > 1) {
      throw new LocationNotFoundError(
        `Several projects are named "${wanted}": ${named.map(describeProject).join(", ")}. Pass the ID of the one you mean as projectId.`
      );
    }
    if (!project) {
      const listed = workspaces.slice(0, MAX_PROJECTS_IN_ERROR);
      const more = workspaces.length - listed.length;
      throw new LocationNotFoundError(
        workspaces.length ? `No project has the ID, slug or name "${wanted}". The projects this server can access are ${listed.map(describeProject).join(", ")}${more ? `, and ${more} more that list-projects shows` : ""}.` : `No project has the ID, slug or name "${wanted}", and this server cannot access any project.`
      );
    }
    if (location.environment === void 0) return { projectId: project.id };
    const environments = (_b = project.environments) != null ? _b : [];
    const wantedEnvironment = location.environment.trim().toLowerCase();
    const namedEnvironments = environments.filter(
      (environment2) => environment2.name.toLowerCase() === wantedEnvironment
    );
    const environment = (_c = environments.find(
      (environment2) => environment2.slug.toLowerCase() === wantedEnvironment
    )) != null ? _c : namedEnvironments.length === 1 ? namedEnvironments[0] : void 0;
    if (!environment) {
      throw new LocationNotFoundError(
        `Project ${describeProject(project)} has no environment "${location.environment}". Its environments are ${environments.map((environment2) => `${environment2.slug} (${environment2.name})`).join(", ")}.`
      );
    }
    return { projectId: project.id, environment: environment.slug };
  });
  const inLocation = (location, signal, run) => __async(void 0, null, function* () {
    try {
      return yield run(location);
    } catch (err) {
      if (!isLocationNotFound(err)) throw err;
      let resolved;
      try {
        resolved = yield resolveLocation(location, signal);
      } catch (lookupErr) {
        if (lookupErr instanceof LocationNotFoundError || isUnauthorized(lookupErr)) {
          throw lookupErr;
        }
        throw err;
      }
      if (resolved.projectId === location.projectId && resolved.environment === location.environment) {
        throw err;
      }
      const result = yield run(resolved);
      const used = [
        resolved.projectId !== location.projectId && `projectId "${resolved.projectId}" for "${location.projectId}"`,
        resolved.environment !== location.environment && `environmentSlug "${resolved.environment}" for "${location.environment}"`
      ].filter(Boolean);
      return __spreadProps(__spreadValues({}, result), {
        [RESOLVED_LOCATION]: resolved,
        content: [
          ...result.content,
          {
            type: "text",
            text: `Note: used ${used.join(" and ")}. Pass these values in later calls.`
          }
        ]
      });
    }
  });
  const server = new import_server.Server(
    {
      name: "Infisical",
      version: packageJson.version
    },
    {
      capabilities: {
        tools: {}
      },
      instructions: SERVER_INSTRUCTIONS
    }
  );
  const isToolEnabled = (name) => env.INFISICAL_ENABLED_TOOLS.includes(name);
  server.setRequestHandler(import_types.ListToolsRequestSchema, () => __async(void 0, null, function* () {
    return {
      tools: allCapabilities.filter(
        (capability) => isToolEnabled(capability.name)
      )
    };
  }));
  const callTool = (req, signal) => __async(void 0, null, function* () {
    var _a, _b, _c, _d;
    try {
      const { name, arguments: args } = req.params;
      if (!ALL_TOOLS.includes(name)) {
        throw new import_types.McpError(
          import_types.ErrorCode.InvalidParams,
          `Unrecognized tool name: ${name}`
        );
      }
      if (!isToolEnabled(name)) {
        throw new ToolNotEnabledError(
          `Tool "${name}" is not enabled on this server. Enabled tools: ${env.INFISICAL_ENABLED_TOOLS.join(", ")}.`
        );
      }
      yield handleAuthentication();
      if (name === "create-secret" /* CreateSecret */) {
        const data = createSecretSchema.zod.parse(args);
        return yield inLocation(
          { projectId: data.projectId, environment: data.environmentSlug },
          signal,
          (location) => __async(void 0, null, function* () {
            var _a2;
            const res = yield secretRequest(
              "POST",
              data.secretName,
              {
                data: __spreadProps(__spreadValues({}, secretLocation(__spreadValues(__spreadValues({}, data), inSecretFields(location)))), {
                  secretValue: (_a2 = data.secretValue) != null ? _a2 : ""
                })
              },
              signal
            );
            if ("approval" in res) return pendingApproval(res.approval);
            return textResult(`Secret created successfully: ${JSON.stringify(maskSecret(res.secret), null, 3)}`);
          })
        );
      }
      if (name === "delete-secret" /* DeleteSecret */) {
        const data = deleteSecretSchema.zod.parse(args);
        return yield inLocation(
          { projectId: data.projectId, environment: data.environmentSlug },
          signal,
          (location) => __async(void 0, null, function* () {
            const res = yield secretRequest(
              "DELETE",
              data.secretName,
              {
                data: secretLocation(__spreadValues(__spreadValues({}, data), inSecretFields(location)))
              },
              signal
            );
            if ("approval" in res) return pendingApproval(res.approval);
            return textResult(`Secret deleted successfully: ${res.secret.secretKey}`);
          })
        );
      }
      if (name === "update-secret" /* UpdateSecret */) {
        const data = updateSecretSchema.zod.parse(args);
        return yield inLocation(
          { projectId: data.projectId, environment: data.environmentSlug },
          signal,
          (location) => __async(void 0, null, function* () {
            const res = yield secretRequest(
              "PATCH",
              data.secretName,
              {
                data: __spreadProps(__spreadValues({}, secretLocation(__spreadValues(__spreadValues({}, data), inSecretFields(location)))), {
                  newSecretName: data.newSecretName,
                  // left undefined, it is not sent and the API keeps the value
                  secretValue: data.secretValue
                })
              },
              signal
            );
            if ("approval" in res) return pendingApproval(res.approval);
            return textResult(`Secret updated successfully. Updated secret: ${JSON.stringify(maskSecret(res.secret), null, 3)}`);
          })
        );
      }
      if (name === "list-secrets" /* ListSecrets */) {
        const data = listSecretsSchema.zod.parse(args);
        return yield inLocation(
          { projectId: data.projectId, environment: data.environmentSlug },
          signal,
          (location) => __async(void 0, null, function* () {
            var _a2;
            const secrets = yield secretRequest(
              "GET",
              void 0,
              {
                params: __spreadProps(__spreadValues({}, secretReadParams(__spreadValues(__spreadValues({}, data), inSecretFields(location)))), {
                  recursive: String(data.recursive)
                })
              },
              signal
            );
            const toListed = (secret) => maskSecret(__spreadValues({
              secretKey: secret.secretKey,
              secretValue: secret.secretValue
            }, data.recursive && { secretPath: secret.secretPath }));
            const response = __spreadValues({
              secrets: secrets.secrets.map(toListed)
            }, secrets.imports && {
              imports: (_a2 = secrets.imports) == null ? void 0 : _a2.map((imp) => __spreadProps(__spreadValues({}, imp), {
                secrets: imp.secrets.map(toListed)
              }))
            });
            return textResult(`${JSON.stringify(response)}`);
          })
        );
      }
      if (name === "get-secret" /* GetSecret */) {
        const data = getSecretSchema.zod.parse(args);
        return yield inLocation(
          { projectId: data.projectId, environment: data.environmentSlug },
          signal,
          (location) => __async(void 0, null, function* () {
            const { secret } = yield secretRequest(
              "GET",
              data.secretName,
              {
                params: secretReadParams(__spreadValues(__spreadValues({}, data), inSecretFields(location)))
              },
              signal
            );
            return textResult(`Secret retrieved successfully: ${JSON.stringify(maskSecret(secret), null, 3)}`);
          })
        );
      }
      if (name === "create-project" /* CreateProject */) {
        const data = createProjectSchema.zod.parse(args);
        const { project } = yield apiRequest(
          "POST",
          "/v2/workspace",
          {
            data: {
              projectName: data.projectName,
              projectDescription: data.description,
              kmsKeyId: data.kmsKeyId,
              slug: data.slug,
              template: data.projectTemplate,
              type: data.type
            }
          },
          signal
        );
        return textResult(`Project created successfully: ${JSON.stringify(toProject(project), null, 3)}`);
      }
      if (name === "create-environment" /* CreateEnvironment */) {
        const data = createEnvironmentSchema.zod.parse(args);
        return yield inLocation(
          { projectId: data.projectId },
          signal,
          (location) => __async(void 0, null, function* () {
            const { environment } = yield apiRequest(
              "POST",
              `/v1/workspace/${encodeURIComponent(location.projectId)}/environments`,
              {
                data: {
                  name: data.name,
                  slug: data.slug,
                  position: data.position
                }
              },
              signal
            );
            return textResult(`Environment created successfully: ${JSON.stringify(environment, null, 3)}`);
          })
        );
      }
      if (name === "create-folder" /* CreateFolder */) {
        const data = createFolderSchema.zod.parse(args);
        return yield inLocation(
          {
            projectId: data.projectId,
            environment: (_a = data.environmentSlug) != null ? _a : data.environment
          },
          signal,
          (location) => __async(void 0, null, function* () {
            const { folder } = yield apiRequest(
              "POST",
              "/v1/folders",
              {
                data: {
                  workspaceId: location.projectId,
                  environment: location.environment,
                  name: data.name,
                  path: data.path,
                  description: data.description
                }
              },
              signal
            );
            return textResult(`Folder created successfully: ${JSON.stringify(folder, null, 3)}`);
          })
        );
      }
      if (name === "list-folders" /* ListFolders */) {
        const data = listFoldersSchema.zod.parse(args);
        const parentPath = data.path.replace(/^\/*/, "/").replace(/\/+$/, "");
        return yield inLocation(
          { projectId: data.projectId, environment: data.environmentSlug },
          signal,
          (location) => __async(void 0, null, function* () {
            const { folders } = yield apiRequest(
              "GET",
              "/v1/folders",
              {
                params: {
                  workspaceId: location.projectId,
                  environment: location.environment,
                  path: parentPath || "/",
                  recursive: String(data.recursive)
                }
              },
              signal
            );
            const response = {
              folders: folders.map((folder) => {
                var _a2;
                return {
                  name: folder.name,
                  path: `${parentPath}${(_a2 = folder.relativePath) != null ? _a2 : `/${folder.name}`}`
                };
              })
            };
            return textResult(JSON.stringify(response));
          })
        );
      }
      if (name === "invite-members-to-project" /* InviteMembersToProject */) {
        const data = inviteMembersToProjectSchema.zod.parse(args);
        if (!((_b = data.emails) == null ? void 0 : _b.length) && !((_c = data.usernames) == null ? void 0 : _c.length)) {
          throw new Error("Either usernames or emails must be provided");
        }
        return yield inLocation(
          { projectId: data.projectId },
          signal,
          (location) => __async(void 0, null, function* () {
            var _a2;
            const { memberships } = yield apiRequest(
              "POST",
              `/v2/workspace/${encodeURIComponent(location.projectId)}/memberships`,
              {
                data: {
                  emails: data.emails,
                  usernames: data.usernames,
                  roleSlugs: data.roleSlugs
                }
              },
              signal
            );
            if (!memberships.length) {
              return textResult(
                "Infisical added no new members. Users who are already members of the project keep the roles they have."
              );
            }
            return textResult(`Members successfully invited to project with the role(s) ${(((_a2 = data.roleSlugs) == null ? void 0 : _a2.length) ? data.roleSlugs : ["member"]).join(", ")}: ${JSON.stringify(memberships, null, 3)}`);
          })
        );
      }
      if (name === "list-projects" /* ListProjects */) {
        const data = listProjectsSchema.zod.parse(args);
        const res = yield apiRequest(
          "GET",
          "/v1/workspace",
          {
            params: {
              // the API has no "all" type; omitting the filter returns every project
              type: data.type === "all" ? void 0 : data.type
            }
          },
          signal
        );
        const search = (_d = data.search) == null ? void 0 : _d.trim().toLowerCase();
        const projects = search ? res.workspaces.filter(
          (workspace) => workspace.name.toLowerCase().includes(search) || workspace.slug.toLowerCase().includes(search)
        ) : res.workspaces;
        return textResult(`Projects retrieved successfully: ${JSON.stringify(projects.map(toProject), null, 3)}`);
      }
      throw new Error(`Unrecognized tool name: ${name}`);
    } catch (err) {
      if (err instanceof import_zod.z.ZodError) {
        throw new Error(
          `Invalid arguments: ${err.issues.map((e) => `${e.path.join(".")}: ${e.message}`).join(", ")}`
        );
      }
      const hint = err instanceof ApiRequestError && errorHint(err, req.params.arguments);
      if (hint) throw new Error(`${err.message}. ${hint}`);
      throw err;
    }
  });
  const callToolWithRelogin = (req, signal) => __async(void 0, null, function* () {
    const tokenBefore = isAuthenticated ? accessToken : null;
    try {
      return yield callTool(req, signal);
    } catch (err) {
      const canLogInAgain = env.INFISICAL_AUTH_METHOD === "universal-auth" /* UniversalAuth */ && tokenBefore !== null;
      if (!canLogInAgain || !isUnauthorized(err)) throw err;
      if (accessToken === tokenBefore) {
        isAuthenticated = false;
      }
      throwIfCancelled(signal);
      return callTool(req, signal);
    }
  });
  const actor = __spreadValues({
    authMethod: env.INFISICAL_AUTH_METHOD
  }, env.INFISICAL_AUTH_METHOD === "universal-auth" /* UniversalAuth */ && {
    clientId: env.INFISICAL_UNIVERSAL_AUTH_CLIENT_ID
  });
  server.setRequestHandler(import_types.CallToolRequestSchema, (req, extra) => __async(void 0, null, function* () {
    const { name, arguments: args } = req.params;
    const startedAt = Date.now();
    const audit = (outcome, error, resolved) => {
      if (!env.INFISICAL_AUDIT_LOG) return;
      const client = server.getClientVersion();
      safeLog(__spreadValues(__spreadValues({
        level: {
          success: "info",
          pending_approval: "info",
          denied: "warn",
          error: "error"
        }[outcome],
        event: "tool_call",
        tool: name,
        outcome,
        durationMs: Date.now() - startedAt,
        actor,
        client: client && { name: client.name, version: client.version },
        arguments: auditedArguments(args)
      }, resolved && { resolved }), error && { error }));
    };
    try {
      const result = yield callToolWithRelogin(req, extra.signal);
      audit(
        PENDING_APPROVAL in result ? "pending_approval" : "success",
        void 0,
        result[RESOLVED_LOCATION]
      );
      return result;
    } catch (err) {
      const message = err.message;
      if (err instanceof import_types.McpError) {
        audit(err instanceof ToolNotEnabledError ? "denied" : "error", message);
        throw err;
      }
      audit("error", message);
      return __spreadValues({ isError: true }, textResult(message));
    }
  }));
  return server;
};
var getStartupLogEntry = (env) => {
  const warnings = [];
  if (!env.INFISICAL_MASK_SECRET_VALUES) {
    warnings.push(
      "Secret values are returned to the model. Set INFISICAL_MASK_SECRET_VALUES=true to mask them."
    );
  }
  const mutatingTools = allCapabilities.filter((capability) => !capability.annotations.readOnlyHint).map((capability) => capability.name).filter((name) => env.INFISICAL_ENABLED_TOOLS.includes(name));
  if (mutatingTools.length) {
    warnings.push(
      `Tools that change data are enabled: ${mutatingTools.join(", ")}. Set INFISICAL_ENABLED_TOOLS to leave them out.`
    );
  }
  return __spreadValues({
    level: warnings.length ? "warn" : "info",
    event: "server_started",
    message: "Infisical MCP Server running on stdio",
    version: packageJson.version,
    // origin only, so a URL with credentials or a path in it is not echoed
    host: new URL(env.INFISICAL_HOST_URL).origin,
    authMethod: env.INFISICAL_AUTH_METHOD,
    enabledTools: env.INFISICAL_ENABLED_TOOLS,
    maskSecretValues: env.INFISICAL_MASK_SECRET_VALUES,
    auditLog: env.INFISICAL_AUDIT_LOG
  }, warnings.length && { warnings });
};
if (require.main === module) {
  process.stderr.on("error", () => {
  });
  const env = getEnvironmentVariables();
  const server = createServer(env);
  (() => __async(void 0, null, function* () {
    yield server.connect(new import_stdio.StdioServerTransport());
    writeLog(getStartupLogEntry(env));
  }))();
}
// Annotate the CommonJS export names for ESM import in node:
0 && (module.exports = {
  createServer,
  getEnvironmentVariables,
  getStartupLogEntry
});
