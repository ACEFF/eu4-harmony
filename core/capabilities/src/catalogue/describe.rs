//! The capabilities, described: what a remote client can ask.
use eu4_harmony_remote::{
    capabilities_with_dev,
    describe::{DescribeAnswer, DescribeRequest, Description},
    API_VERSION,
};

pub fn run(request: DescribeRequest) -> DescribeAnswer {
    match request {
        DescribeRequest::All {} => DescribeAnswer::All(Description { api_version: API_VERSION, capabilities: capabilities_with_dev(cfg!(feature = "dev")) }),
    }
}
