# {{task_id}}: {{title}}

## Description
[Detailed description of the work]

## Requirement Classification
- **Type**: {{type}}
- **Rationale**: [Why this classification applies]
- **Regression Risk**: [Low | Medium | High] - [existing behavior that must not regress]

## Knowledge References
- [ ] Relevant `knowledgebase/` docs/patterns identified and reviewed
  - [Path or note on what was consulted]

## Existing Codebase Guide
- [ ] Existing implementation inspected before coding
  - **Relevant Code Paths**: [files/directories/modules/tests to follow]
  - **Patterns To Reuse**: [existing code style, layering, APIs, tests, documentation comments, or conventions]

## Code Structure Diagram
```text
[Show the directory tree or relationship diagram for files/modules this task will touch.]
```

## UI Mockups
[Required for frontend/UI tasks and enhancements. Use `N/A` only when this task has no user-facing UI impact.]

```text
[Low-fidelity mockup showing the screen/component/flow this task will implement or change.]
```

- **Responsive Variants**: [desktop/tablet/mobile differences, or N/A]
- **States Covered**: [loading, empty, error, success, validation, disabled, permissions, destructive confirmation, or N/A]
- **Interaction Notes**: [focus order, keyboard behavior, labels, navigation, animation/reduced-motion, or N/A]
- **Accessibility Notes**: [contrast, semantic structure, screen-reader text, touch target sizing, or N/A]

## Objectives
- [ ] [Objective 1]
- [ ] [Objective 2]

## Affected Paths
{{paths}}

## Depends On
{{depends}}

## Branches
- **Working Branch**: {{branch}}
- **Merge Target**: {{target}}

## Testing (TDD)
- [ ] Unit tests written before implementation
- [ ] Unit tests passing
- [ ] Regression tests or validation added for affected existing behavior
- [ ] Existing relevant test suites passing

## Security
- [ ] STRIDE threat model reviewed (or N/A — no trust boundary, input, auth, data, or resource change)
- **STRIDE Mitigations & Sad-Path Tests**: [Specific S/T/R/I/D/E controls and malicious-input / abuse-case tests to verify, or N/A]
- [ ] Security audited
- [ ] Security audit passed

## Code Quality
- [ ] Implementation follows existing codebase patterns
- [ ] No unnecessary comments added; code is self-documenting where practical
- [ ] Documentation-generator comments are present only where useful, such as JSDoc, PHPDoc, Swagger/OpenAPI, or equivalent

## Knowledge Updates
- [ ] New patterns/lessons learned documented in `knowledgebase/best-practices/` (or N/A if none)

## Status
- [ ] Pending
