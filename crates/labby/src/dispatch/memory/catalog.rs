use labby_primitives::action::{ActionSpec, ParamSpec};

const TEXT_PARAM: ParamSpec = ParamSpec {
    name: "text",
    ty: "string",
    required: true,
    description: "The fact, in 1 to 1000 characters, so that it makes sense by itself. Passwords, tokens and keys are refused",
};

const ID_PARAM: ParamSpec = ParamSpec {
    name: "id",
    ty: "string",
    required: true,
    description: "The `id` of a fact from `memory.list` or `memory.search`",
};

const PREVIOUS_TEXT_PARAM: ParamSpec = ParamSpec {
    name: "previous_text",
    ty: "string",
    required: true,
    description: "The whole text of the fact as you read it, so that a newer text is not lost",
};

const fn action(
    name: &'static str,
    description: &'static str,
    params: &'static [ParamSpec],
    returns: &'static str,
) -> ActionSpec {
    ActionSpec {
        name,
        description,
        destructive: false,
        requires_admin: false,
        params,
        returns,
        output_schema: None,
    }
}

/// Action catalog for Memory.
pub const ACTIONS: &[ActionSpec] = &[
    action("help", "Show this action catalog", &[], "Catalog"),
    action(
        "schema",
        "Return the parameter schema for a named action",
        &[ParamSpec {
            name: "action",
            ty: "string",
            required: true,
            description: "Action name to describe",
        }],
        "Schema",
    ),
    action(
        "memory.save",
        "Remember one lasting fact for the person, such as a preference, a rule or a decision. Says whether it was there already",
        &[TEXT_PARAM],
        "MemorySaved",
    ),
    action(
        "memory.search",
        "Find the person's facts by words and by meaning, the best first",
        &[
            ParamSpec {
                name: "query",
                ty: "string",
                required: true,
                description: "A question or words. The first 500 characters are read",
            },
            ParamSpec {
                name: "limit",
                ty: "integer",
                required: false,
                description: "How many facts to return, 1 to 10 (default: 5)",
            },
        ],
        "MemoryFacts",
    ),
    action(
        "memory.recall",
        "Get the few facts that clearly fit a message, as a quote to put into a chat. Returns none when nothing fits or memory is off. For apps that run chats; to look something up, use `memory.search`",
        &[
            ParamSpec {
                name: "message",
                ty: "string",
                required: true,
                description: "What the person wrote. The first 500 characters are read",
            },
            ParamSpec {
                name: "about",
                ty: "string",
                required: false,
                description: "What the chat is about, such as an issue's key. It decides between facts that fit equally well",
            },
            ParamSpec {
                name: "max_facts",
                ty: "integer",
                required: false,
                description: "The most facts to return, 1 to 10 (default: 3)",
            },
            ParamSpec {
                name: "max_chars",
                ty: "integer",
                required: false,
                description: "The most characters that the facts have together, 1 to 4000 (default: 900)",
            },
        ],
        "MemoryRecalled",
    ),
    action(
        "memory.list",
        "List the person's facts, the newest first, 100 at a time",
        &[ParamSpec {
            name: "before",
            ty: "string",
            required: false,
            description: "The `next_before` of the page before; omit for the newest",
        }],
        "MemoryPage",
    ),
    action(
        "memory.edit",
        "Change the text of a fact",
        &[ID_PARAM, TEXT_PARAM, PREVIOUS_TEXT_PARAM],
        "MemoryEdited",
    ),
    ActionSpec {
        destructive: true,
        ..action(
            "memory.forget",
            "Forget a fact for good. Says whether it was there",
            &[ID_PARAM, PREVIOUS_TEXT_PARAM],
            "MemoryForgotten",
        )
    },
    action(
        "memory.import",
        "Save up to 500 facts at once, for a person who moves their facts to Labby. Agents cannot use it. Repeating it adds nothing twice",
        &[ParamSpec {
            name: "facts",
            ty: "object[]",
            required: true,
            description: "The facts from the oldest to the newest, each with its `text` and, if known, `at`, the time it was saved (RFC 3339)",
        }],
        "MemoryImported",
    ),
    action(
        "memory.settings",
        "Show whether memory is on and how many facts it holds, or turn it on or off. Only the person can turn it. While it is off, facts are kept but not used",
        &[ParamSpec {
            name: "on",
            ty: "boolean",
            required: false,
            description: "`true` or `false` to turn memory on or off; omit to only look",
        }],
        "MemorySettings",
    ),
];
