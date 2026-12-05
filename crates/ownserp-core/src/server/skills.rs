use rmcp::model::{Resource, Skill, SkillFrontmatter, SkillResource, SkillResources};

use crate::skill::{SKILL_URI, skill_markdown, skill_resources};

const SKILL_ROOT_URI: &str = "skill://ownserp";

fn frontmatter() -> Option<SkillFrontmatter> {
    let (block, _) = skill_markdown()
        .strip_prefix("---\n")?
        .split_once("\n---\n")?;
    let fields: Vec<(&str, &str)> = block
        .lines()
        .map(|line| line.split_once(": "))
        .collect::<Option<_>>()?;
    let value_of = |wanted: &str| {
        fields
            .iter()
            .find(|(key, _)| *key == wanted)
            .map(|(_, value)| *value)
    };
    let mut frontmatter = SkillFrontmatter::new(value_of("name")?, value_of("description")?);
    for (key, value) in &fields {
        if !matches!(*key, "name" | "description") {
            frontmatter = frontmatter.with_field(*key, *value);
        }
    }
    Some(frontmatter)
}

fn served_skill() -> Option<Skill> {
    let files = vec![SkillResource::from_bytes(
        SKILL_URI,
        skill_markdown().as_bytes(),
    )];
    Some(Skill::new(
        SKILL_URI,
        frontmatter()?,
        SkillResources::Files(files),
    ))
}

pub(super) fn skills() -> Vec<Skill> {
    served_skill().into_iter().collect()
}

pub(super) fn skill_at(uri: &str) -> Option<Skill> {
    served_skill().filter(|skill| skill.uri == uri)
}

pub(super) fn directory_children(uri: &str) -> Option<Vec<Resource>> {
    (uri.trim_end_matches('/') == SKILL_ROOT_URI).then(skill_resources)
}

pub(super) fn echoed_uri(uri: &str) -> String {
    uri.chars()
        .filter(|character| !character.is_control())
        .take(256)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skill::SKILL_NAME;

    #[test]
    fn the_served_skill_is_valid_and_its_manifest_matches_the_embedded_text() {
        let listed = skills();
        assert_eq!(listed.len(), 1);
        let skill = listed.first().expect("skill");
        assert_eq!(skill.uri, SKILL_URI);
        assert_eq!(skill.name(), SKILL_NAME);
        assert!(skill.frontmatter.description.starts_with("Load this skill"));
        skill.validate().expect("a valid skill entry");
        let SkillResources::Files(files) = &skill.resources else {
            panic!("the skill lists its files");
        };
        let file = files.first().expect("SKILL.md");
        file.verify(skill_markdown().as_bytes())
            .expect("the digest matches the embedded text");
    }

    #[test]
    fn only_the_skill_uri_and_its_folder_are_served() {
        assert!(skill_at(SKILL_URI).is_some());
        assert!(skill_at("skill://ownserp/other.md").is_none());
        assert!(directory_children("skill://ownserp").is_some());
        assert!(directory_children("skill://ownserp/").is_some());
        assert!(directory_children("skill://other").is_none());
        assert_eq!(echoed_uri("a\nb").as_str(), "ab");
        assert_eq!(echoed_uri(&"x".repeat(400)).len(), 256);
    }
}
