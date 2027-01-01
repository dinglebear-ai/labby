use labby_primitives::action::{ActionSpec, ParamSpec};

const MESSAGES_PARAM: ParamSpec = ParamSpec {
    name: "messages",
    ty: "json",
    required: true,
    description: "The A2UI 1.0 messages in order, as a list or as its JSON text: `createSurface` with its `catalogId` and `components`, and `updateDataModel` for the data",
};

/// Action catalog for A2UI.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "help",
        description: "Show this action catalog",
        destructive: false,
        requires_admin: false,
        params: &[],
        returns: "Catalog",
        output_schema: None,
    },
    ActionSpec {
        name: "schema",
        description: "Return the parameter schema for a named action",
        destructive: false,
        requires_admin: false,
        params: &[ParamSpec {
            name: "action",
            ty: "string",
            required: true,
            description: "Action name to describe",
        }],
        returns: "Schema",
        output_schema: None,
    },
    ActionSpec {
        name: "a2ui.catalogs",
        description: "List the component catalogs: the official ones of A2UI, and each file that an app put in `a2ui/catalogs` in Labby's home. Names the files that could not be used and why",
        destructive: false,
        requires_admin: false,
        params: &[],
        returns: "A2uiCatalogs",
        output_schema: None,
    },
    ActionSpec {
        name: "a2ui.catalog",
        description: "Read one catalog: how to use it and what each component and function is for. Name some in `components` or `functions` for their full schemas",
        destructive: false,
        requires_admin: false,
        params: &[
            ParamSpec {
                name: "catalog",
                ty: "string",
                required: true,
                description: "The `id` of a catalog from `a2ui.catalogs`",
            },
            ParamSpec {
                name: "components",
                ty: "string[]",
                required: false,
                description: "Return the schemas of these components, and the definitions they use",
            },
            ParamSpec {
                name: "functions",
                ty: "string[]",
                required: false,
                description: "Return the schemas of these functions, and the definitions they use",
            },
            ParamSpec {
                name: "whole",
                ty: "boolean",
                required: false,
                description: "Return the whole catalog file. For programs: it can be hundreds of kilobytes",
            },
        ],
        returns: "A2uiCatalog",
        output_schema: None,
    },
    ActionSpec {
        name: "a2ui.check",
        description: "Check a surface without showing it. Names each problem with the place and the component, and what draws but may not be meant",
        destructive: false,
        requires_admin: false,
        params: &[MESSAGES_PARAM],
        returns: "A2uiReport",
        output_schema: None,
    },
    ActionSpec {
        name: "a2ui.show",
        description: "Show a surface to the person, in a client that draws its catalogs. `drawn` says whether this one does; if not, the person sees only `text`. A surface with a problem is refused. In Code Mode the last surface of a run is shown",
        destructive: false,
        requires_admin: false,
        params: &[
            MESSAGES_PARAM,
            ParamSpec {
                name: "text",
                ty: "string",
                required: true,
                description: "What the surface says, in words, for a client that does not draw it",
            },
        ],
        returns: "A2uiShown",
        output_schema: None,
    },
];
