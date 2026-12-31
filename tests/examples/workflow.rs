#[derive(laravel::queue::Queueable)]
pub struct ApproveExpense {
    pub expense_id: i64,
}
#[laravel::workflow::workflow(name = "approve-expense")]
impl ApproveExpense {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<()> {
        Ok(())
    }
}
