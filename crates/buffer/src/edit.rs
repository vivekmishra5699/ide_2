/// Represents a single edit operation on a buffer.
#[derive(Debug, Clone)]
pub enum Edit {
    Insert { offset: usize, text: String },
    Delete { offset: usize, text: String },
}

impl Edit {
    /// Create the inverse of this edit (for undo).
    pub fn inverse(&self) -> Edit {
        match self {
            Edit::Insert { offset, text } => Edit::Delete {
                offset: *offset,
                text: text.clone(),
            },
            Edit::Delete { offset, text } => Edit::Insert {
                offset: *offset,
                text: text.clone(),
            },
        }
    }
}
