//! Optional Skills directory adapter, for Labby's own Skills and those passed
//! on from connected servers.

use crate::mcp::context::{auth_context_from_extensions, code_mode_read_scope_allowed};
use crate::mcp::server::LabMcpServer;
use crate::skills::{
    directory::{DirectoryParams, directory_page},
    facade::directory_skill_listing,
};
use rmcp::{
    RoleServer,
    model::{CustomRequest, CustomResult, ErrorData},
    service::RequestContext,
};

impl LabMcpServer {
    /// Directories come from the manifests that `skills/list` shows, so every
    /// route with Skills and Resources has them, whoever the Skills are from.
    pub(crate) fn supports_skill_directories(&self) -> bool {
        self.route_scope.exposes_skills() && self.route_scope.exposes_resources()
    }

    pub(crate) async fn handle_skill_directory_request(
        &self,
        request: &CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let auth = auth_context_from_extensions(&context.extensions);
        if !code_mode_read_scope_allowed(auth) {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode::INVALID_REQUEST,
                "reading skill directories requires lab:read",
                None,
            ));
        }
        if !self.supports_skill_directories() {
            return Err(ErrorData::invalid_params(
                "directory reading is unavailable for this route",
                None,
            ));
        }
        let params = request
            .params_as::<DirectoryParams>()
            .map_err(|error| ErrorData::invalid_params(error.to_string(), None))?
            .ok_or_else(|| ErrorData::invalid_params("directory read requires uri", None))?;
        let registry = self
            .skill_registry_context(context)
            .await
            .map_err(super::skills::skill_read_error)?;
        let listing = directory_skill_listing(&registry, &params.uri)
            .await
            .map_err(super::skills::skill_read_error)?;
        let page = directory_page(&listing, &params, &registry.catalog_visibility_key())
            .map_err(super::skills::skill_read_error)?;
        let mut manifests = std::collections::HashMap::with_capacity(listing.skills.len());
        for skill in &listing.skills {
            manifests.entry(skill.uri.as_str()).or_insert(skill);
        }
        let resources = page
            .resources
            .iter()
            .map(|child| {
                if let Some(skill) = manifests.get(child.uri.as_str()) {
                    return super::handlers_resources::skill_manifest_resource(skill);
                }
                let mut resource = rmcp::model::Resource::new(&child.uri, &child.name);
                resource.mime_type = child.mime_type.clone();
                resource
            })
            .collect::<Vec<_>>();
        let mut result = serde_json::to_value(page)
            .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        result["resources"] = serde_json::to_value(resources)
            .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        Ok(CustomResult::new(result))
    }
}
