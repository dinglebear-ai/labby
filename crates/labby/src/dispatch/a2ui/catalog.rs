use labby_primitives::action::{ActionSpec, ParamSpec};

const MESSAGES_PARAM: ParamSpec = ParamSpec::required(
    "messages",
    "json",
    "The A2UI 1.0 messages in order, as a list or as its JSON text: `createSurface` with its `catalogId` and `components`, and `updateDataModel` for the data",
);

/// Action catalog for A2UI.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new("help", "Show this action catalog", "Catalog"),
    ActionSpec::new("schema", "Return the parameter schema for a named action", "Schema").params(&[ParamSpec::required("action", "string", "Action name to describe")]),
    ActionSpec::new("a2ui.catalogs", "List the component catalogs: the official ones of A2UI, and each file that an app put in `a2ui/catalogs` in Labby's home. Names the files that could not be used and why", "A2uiCatalogs"),
    ActionSpec::new("a2ui.catalog", "Read one catalog: how to use it and what each component and function is for. Name some in `components` or `functions` for their full schemas", "A2uiCatalog").params(&[
            ParamSpec::required("catalog", "string", "The `id` of a catalog from `a2ui.catalogs`"),
            ParamSpec::optional("components", "string[]", "Return the schemas of these components, and the definitions they use"),
            ParamSpec::optional("functions", "string[]", "Return the schemas of these functions, and the definitions they use"),
            ParamSpec::optional("whole", "boolean", "Return the whole catalog file. For programs: it can be hundreds of kilobytes"),
        ]),
    ActionSpec::new("a2ui.check", "Check a surface without showing it. Names each problem with the place and the component, and what draws but may not be meant", "A2uiReport").params(&[MESSAGES_PARAM]),
    ActionSpec::new("a2ui.show", "Show a surface to the person, in a client that draws its catalogs. `drawn` says whether this one does; if not, the person sees only `text`. A surface with a problem is refused. In Code Mode the last surface of a run is shown", "A2uiShown").params(&[
            MESSAGES_PARAM,
            ParamSpec::required("text", "string", "What the surface says, in words, for a client that does not draw it"),
        ]),
];
