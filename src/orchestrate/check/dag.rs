//! Graph checks for `flow.steps`: ids, `needs` edges, cycles and ancestors.
//!
//! Ancestors are the transitive `needs` closure; `/steps/<id>` may only read
//! one of them, which turns "read before write" into a load error (491 §3).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::kernel::registry::valid_id;

use super::budget::MAX_NEEDS;
use super::error::{Code, Error};
use super::RawStep;

pub(crate) struct Graph {
    /// Per step id: every step reachable by following `needs`.
    pub(crate) ancestors: BTreeMap<String, BTreeSet<String>>,
}

pub(crate) fn build(steps: &[RawStep]) -> Result<Graph, Error> {
    let mut positions: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, step) in steps.iter().enumerate() {
        if !valid_id(&step.id) {
            return Err(Error::new(
                Code::Steps,
                format!(
                    "step id \"{}\" is invalid; expected [a-z0-9][a-z0-9_-]{{0,63}}",
                    step.id
                ),
            ));
        }
        if positions.insert(step.id.as_str(), index).is_some() {
            return Err(Error::new(
                Code::Steps,
                format!("duplicate step id \"{}\"", step.id),
            ));
        }
    }

    let mut indegree = vec![0usize; steps.len()];
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); steps.len()];
    for (index, step) in steps.iter().enumerate() {
        if step.needs.len() > MAX_NEEDS {
            return Err(Error::limit(format!(
                "step \"{}\" has {} needs; the limit is {MAX_NEEDS}",
                step.id,
                step.needs.len()
            )));
        }
        let mut seen = BTreeSet::new();
        for need in &step.needs {
            if need == &step.id {
                return Err(Error::new(
                    Code::Edge,
                    format!("step \"{}\" needs itself", step.id),
                ));
            }
            if !seen.insert(need.as_str()) {
                return Err(Error::new(
                    Code::Edge,
                    format!("step \"{}\" lists need \"{}\" twice", step.id, need),
                ));
            }
            let Some(target) = positions.get(need.as_str()).copied() else {
                return Err(Error::new(
                    Code::Edge,
                    format!("step \"{}\" needs unknown step \"{}\"", step.id, need),
                ));
            };
            out[target].push(index);
            indegree[index] += 1;
        }
    }

    // Kahn's algorithm: a leftover node means a cycle. The walk below finds a
    // concrete path so the issue names the steps, not just "a cycle".
    let mut queue: VecDeque<usize> = (0..steps.len())
        .filter(|index| indegree[*index] == 0)
        .collect();
    let mut order = Vec::with_capacity(steps.len());
    while let Some(index) = queue.pop_front() {
        order.push(index);
        for next in &out[index] {
            indegree[*next] -= 1;
            if indegree[*next] == 0 {
                queue.push_back(*next);
            }
        }
    }
    if order.len() != steps.len() {
        return Err(Error::new(
            Code::Edge,
            cycle_detail(steps, &positions, &indegree),
        ));
    }

    let mut ancestors: Vec<BTreeSet<String>> = vec![BTreeSet::new(); steps.len()];
    for index in order {
        let mut set = BTreeSet::new();
        for need in &steps[index].needs {
            set.insert(need.clone());
            let need_index = positions[need.as_str()];
            set.extend(ancestors[need_index].iter().cloned());
        }
        ancestors[index] = set;
    }
    let by_id = steps
        .iter()
        .enumerate()
        .map(|(index, step)| (step.id.clone(), ancestors[index].clone()))
        .collect();
    Ok(Graph { ancestors: by_id })
}

fn cycle_detail(
    steps: &[RawStep],
    positions: &BTreeMap<&str, usize>,
    indegree: &[usize],
) -> String {
    let mut current = indegree
        .iter()
        .position(|degree| *degree > 0)
        .unwrap_or_default();
    let mut path: Vec<usize> = Vec::new();
    loop {
        if let Some(start) = path.iter().position(|index| *index == current) {
            let mut names: Vec<&str> = path[start..]
                .iter()
                .map(|index| steps[*index].id.as_str())
                .collect();
            names.push(steps[current].id.as_str());
            return format!("needs cycle: {}", names.join(" -> "));
        }
        path.push(current);
        let next = steps[current]
            .needs
            .iter()
            .map(|need| positions[need.as_str()])
            .find(|index| indegree[*index] > 0);
        match next {
            Some(index) => current = index,
            None => {
                return format!(
                    "needs cycle involving {}",
                    steps
                        .iter()
                        .map(|step| step.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
    }
}
