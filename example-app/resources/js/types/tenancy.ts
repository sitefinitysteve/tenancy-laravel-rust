export type Tenant = {
    id: number;
    slug: string;
    name: string;
    down_since: string | null;
    /** Loaded with the current tenant by `find_with`, from the central database. */
    creator?: { id: number; name: string } | null;
};

/** A tenant's copy of a central user. `name` and `email` follow the user; `role` is the tenant's. */
export type Member = {
    id: number;
    user_id: number;
    name: string;
    email: string;
    role: string;
};

export type Project = {
    id: number;
    name: string;
    member_id: number | null;
    member?: Member | null;
    created_at: string;
};
